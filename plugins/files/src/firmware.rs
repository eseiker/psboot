//! An ISO image started by the firmware after a restart, as a CD: psboot-stub gets where the file is on its
//! partition (psboot_efiboot::Chain) and starts the image's EFI boot loader. Windows' installers and other images
//! psboot cannot boot itself; real UEFI only.
use super::*;
use psboot_efiboot::{self as efi, Chain, VARS, Vars, block, extents};

#[cfg(target_arch = "x86_64")]
const LOADER: [&str; 3] = ["efi", "boot", "bootx64.efi"];
#[cfg(not(target_arch = "x86_64"))]
const LOADER: [&str; 3] = ["efi", "boot", "bootaa64.efi"];

/// The image's EFI boot loader, mounted on `mnt`, in whatever case its names are.
fn loader(mnt: &str) -> Option<String> {
    let p = LOADER.iter().try_fold(mnt.to_string(), |dir, n| at(dir, n))?;
    is_file(&p).then_some(p)
}

/// Whether the image mounted on `mnt` is Windows' installer, which the windows plugin starts here.
pub fn windows_setup(mnt: &str) -> bool {
    let has = |p: &str| p.split('/').try_fold(mnt.to_string(), at).is_some();
    efi::here()
        && has("sources/boot.wim")
        && ["install.wim", "install.esd", "install.swm"].iter().any(|f| has(&format!("sources/{f}")))
}

fn at(dir: String, n: &str) -> Option<String> {
    list(&dir).into_iter().find(|f| f.eq_ignore_ascii_case(n)).map(|f| join(&dir, &f))
}

/// Whether the image mounted on `mnt` boots that way here.
pub fn can(mnt: &str) -> bool {
    efi::here() && loader(mnt).is_some()
}

/// Starts `iso` on `d`, mounted on `mnt`: returns why it did not.
pub fn boot(d: &Disk, iso: &str, mnt: &str) -> String {
    host::busy(&format!("Finding {} on {}", name(iso), d.dev));
    let set = || {
        let (part, _) = efi::partition(&d.dev).ok_or("not on a partition")?;
        let extents = extents(iso)?;
        let file = block(&loader(mnt).ok_or("no EFI boot loader")?)?;
        check(&d.dev, iso, &extents, file.0)?;
        Chain { part: &part, size: size_of(iso), file, extents: &extents }.set(&Vars(VARS))
    };
    if let Err(e) = set() {
        host::log(&format!("cannot start {} through the firmware: {e}", name(iso)));
        return e;
    }
    host::log(&format!("booting {} through the firmware, after a restart", name(iso)));
    host::restart()
}

/// Whether the boot loader starts at `file` in `iso`, and there on `dev` through `extents`.
fn check(dev: &str, iso: &str, extents: &[(u64, u64)], file: u64) -> Result<(), String> {
    let mz = |p: &str, at: u64| {
        let fd = fs::open(p, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?;
        let mut b = [0; 2];
        (rustix::io::pread(&fd, &mut b, at).ok()? == 2 && b == *b"MZ").then_some(())
    };
    mz(iso, file).ok_or(format!("{}: no EFI program at {file}", name(iso)))?;
    let mut at = file;
    let &(on, _) = extents
        .iter()
        .find(|&&(_, len)| {
            at < len || {
                at -= len;
                false
            }
        })
        .ok_or("past the image's end")?;
    mz(dev, on + at).ok_or(format!("{dev}: the image is not where its file system says ({})", on + at))
}
