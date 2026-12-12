//! What psboot does for the entry it boots in place of systemd-stub and systemd-boot's last steps, which a kexec
//! runs neither of: [`Stub::entry`] picks the [`Step`]s once, from what the entry is, and each runs at its point of
//! the boot.
use crate::{bli, log, measure};
use psboot_core::extras;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// One of them, in the order they run.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    /// A UKI's addons ([`extras::addons`]): their kernel arguments at the end of its command line, their
    /// DeviceTree in place of its own.
    Addons,
    /// The SMBIOS OEM string's kernel arguments, at the end of a UKI's command line.
    SmbiosCmdline,
    /// A UKI's initrd as systemd-stub lays it out ([`beside`]).
    Extras,
    /// The boot counted, the random seed of its boot partition used and replaced ([`bli::before_boot`]).
    Seed,
    /// What boots measured into the TPM once it is loaded ([`measure`]); an error refuses it.
    Measure,
}

const UKI: &[Step] = &[Step::Addons, Step::SmbiosCmdline, Step::Extras, Step::Seed, Step::Measure];
const ENTRY: &[Step] = &[Step::Seed, Step::Measure];
const OTHER: &[Step] = &[Step::Measure];

pub struct Stub {
    steps: &'static [Step],
    uki: Option<measure::Uki>,
    /// A signed UKI's own command line, locked down: psboot adds nothing to it, as systemd-stub.
    pub sealed: bool,
    /// The entry's own DeviceTree for its kernel.
    pub tree: Option<Vec<u8>>,
}

impl Stub {
    /// A disk's entry: a UKI (its file, the copy [`measure::staged`] made of it, its profile) gets what
    /// systemd-stub adds; else a Type #1 entry, or one edited.
    pub fn entry(uki: Option<(PathBuf, PathBuf, u32)>) -> Stub {
        let uki = uki.map(|(path, image, profile)| measure::Uki {
            path,
            image,
            profile,
            sets: vec![],
            addons: extras::Addons::default(),
            smbios: None,
        });
        Stub { steps: if uki.is_some() { UKI } else { ENTRY }, uki, sealed: false, tree: None }
    }

    /// A kernel typed or handed over by a plugin.
    #[cfg_attr(not(any(feature = "commands", feature = "plugins")), allow(dead_code))]
    pub fn other() -> Stub {
        Stub { steps: OTHER, uki: None, sealed: false, tree: None }
    }

    /// The entry's files are read: its initrd and options, as the steps change them.
    pub fn files(&mut self, mut initrd: PathBuf, mut options: Vec<String>) -> (PathBuf, Vec<String>) {
        let Some(u) = &mut self.uki else { return (initrd, options) };
        let words = |s: &String| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        for s in self.steps {
            match s {
                Step::Addons => {
                    u.addons = extras::addons(&u.path, u.profile, psboot_core::chid::Machine::this(), &trusted);
                    options.extend(words(&u.addons.cmdline));
                    if !(cfg!(target_arch = "aarch64") && !crate::policy().locked) && !u.addons.trees.is_empty() {
                        log!(
                            "the addons' DeviceTrees are left out: only arm64 kernels take one, and not when locked down"
                        );
                        u.addons.trees.clear();
                    }
                    self.tree = u.addons.trees.last().cloned().or(self.tree.take());
                }
                Step::SmbiosCmdline => {
                    u.smbios = extras::smbios_cmdline();
                    options.extend(u.smbios.iter().flat_map(words));
                }
                Step::Extras => {
                    u.sets = extras::initrd(&u.path);
                    initrd = beside(u, initrd);
                }
                Step::Seed | Step::Measure => {}
            }
        }
        (initrd, options)
    }

    /// It is about to boot from root `dev` on /mnt, its entry in `file`: a kernel argument for it, naming the
    /// entry whose boot was counted; none for a sealed command line. A UKI counted is measured under its new name.
    pub fn before(&mut self, dev: &Path, file: &Path) -> Option<String> {
        if !self.steps.contains(&Step::Seed) {
            return None;
        }
        let id = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
        let entry = self.uki.as_mut().filter(|u| id(&u.path).is_some_and(|i| Some(i) == id(file)));
        let counted = bli::before_boot(dev, file, !self.sealed)?;
        if let Some(u) = entry {
            if u.image == u.path {
                u.image = counted.file.clone();
            }
            u.path = counted.file;
        }
        counted.arg
    }

    /// `kernel`, `initrd` and `cmdline` are loaded: an error refuses them.
    pub fn loaded(&self, kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
        match self.steps.contains(&Step::Measure) {
            true => measure::boot(kernel, initrd, cmdline, self.uki.as_ref()),
            false => Ok(()),
        }
    }
}

/// An addon as the firmware would load it for systemd-stub: under Secure Boot, only one a trusted key signed.
fn trusted(addon: &Path, b: &[u8]) -> bool {
    let refused = crate::policy()
        .locked
        .then(|| psboot_sig::pe::verify(b).and_then(|()| psboot_sig::sbat::verify(b)).err())
        .flatten();
    if let Some(e) = &refused {
        log!("Secure Boot refused {}: {e}", addon.display());
    }
    refused.is_none()
}

/// The UKI's `initrd` as systemd-stub lays it out: the addons' microcode before it, the last first; after it
/// what is beside the UKI, the sections of its own that go to /.extra, and the addons' initrds.
fn beside(u: &measure::Uki, initrd: PathBuf) -> PathBuf {
    let embedded = extras::embedded(&u.image, u.profile);
    let front: Vec<&[u8]> = u.addons.ucode.iter().rev().map(Vec::as_slice).collect();
    let back = u.sets.iter().map(|(_, b)| b).chain([&embedded]).chain(&u.addons.initrds);
    let back: Vec<&[u8]> = back.map(Vec::as_slice).filter(|b| !b.is_empty()).collect();
    if front.is_empty() && back.is_empty() {
        return initrd;
    }
    let out = Path::new(psboot_core::SCRATCH).join("initrd-extras");
    match joined(&front, &initrd, &back, &out) {
        Ok(()) => {
            if !(u.sets.is_empty() && u.addons.is_empty()) {
                log!("with what is beside {}: {}", u.path.display(), listed(u));
            }
            if initrd.starts_with(psboot_core::SCRATCH) {
                let _ = fs::remove_file(&initrd);
            }
            out
        }
        Err(e) => {
            log!("cannot add what is beside {} ({e}); booting without it", u.path.display());
            initrd
        }
    }
}

/// What [`beside`] found, for the log.
fn listed(u: &measure::Uki) -> String {
    let a = &u.addons;
    let found = [
        (!u.sets.is_empty(), "credentials or extensions"),
        (!a.cmdline.is_empty(), "addon kernel arguments"),
        (!a.trees.is_empty(), "an addon DeviceTree"),
        (!a.ucode.is_empty(), "addon microcode"),
        (!a.initrds.is_empty(), "addon initrds"),
    ];
    found.iter().filter(|f| f.0).map(|f| f.1).collect::<Vec<_>>().join(", ")
}

/// `front`, the file `initrd` and `back` as the file `out`, each at a multiple of 4, where the kernel looks for
/// the next archive.
fn joined(front: &[&[u8]], initrd: &Path, back: &[&[u8]], out: &Path) -> io::Result<()> {
    let mut f = fs::File::create(out)?;
    let mut put = |r: &mut dyn io::Read| -> io::Result<()> {
        let n = io::copy(r, &mut f)?;
        f.write_all(&[0; 3][..(n.next_multiple_of(4) - n) as usize])
    };
    front.iter().try_for_each(|&(mut b)| put(&mut b))?;
    put(&mut psboot_core::open_file(initrd, 0)?)?;
    back.iter().try_for_each(|&(mut b)| put(&mut b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initrd_laid_out() {
        let d = std::env::temp_dir().join(format!("psboot-stub-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("initrd"), b"INITRD").unwrap();
        joined(&[b"U2", b"U1"], &d.join("initrd"), &[b"CRED5", b"MORE"], &d.join("out")).unwrap();
        assert_eq!(fs::read(d.join("out")).unwrap(), b"U2\0\0U1\0\0INITRD\0\0CRED5\0\0\0MORE");
        assert!(joined(&[], &d.join("none"), &[], &d.join("out")).is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
