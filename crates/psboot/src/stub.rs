//! What psboot does for the entry it boots in place of systemd-stub and systemd-boot's last steps, which a kexec
//! runs neither of: [`Stub::entry`] picks the [`Step`]s once, from what the entry is, and each runs at its point of
//! the boot.
use crate::{bli, log, measure, scratch};
use psboot_core::extras;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One of them, in the order they run.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    /// The SMBIOS OEM string's kernel arguments, at the end of a UKI's command line.
    SmbiosCmdline,
    /// The credentials and extensions beside a UKI, added to its initrd ([`extras::initrd`]).
    Extras,
    /// The boot counted, the random seed of its boot partition used and replaced ([`bli::before_boot`]).
    Seed,
    /// What boots measured into the TPM once it is loaded ([`measure`]); an error refuses it.
    Measure,
}

const UKI: &[Step] = &[Step::SmbiosCmdline, Step::Extras, Step::Seed, Step::Measure];
const ENTRY: &[Step] = &[Step::Seed, Step::Measure];
/// A kernel typed or handed over by a plugin.
const OTHER: &[Step] = &[Step::Measure];

pub struct Stub {
    steps: &'static [Step],
    uki: Option<measure::Uki>,
}

/// The entry's, until its kernel is loaded.
static KEPT: Mutex<Option<Stub>> = Mutex::new(None);

impl Stub {
    /// A disk's entry: a UKI (its file and profile) gets what systemd-stub adds; else a Type #1 entry, or one
    /// edited.
    pub fn entry(uki: Option<(PathBuf, u32)>) -> Stub {
        let uki = uki.map(|(path, profile)| measure::Uki { path, profile, sets: vec![] });
        Stub { steps: if uki.is_some() { UKI } else { ENTRY }, uki }
    }

    /// The entry's files are read: its initrd and options, as the steps change them.
    pub fn files(&mut self, mut initrd: PathBuf, mut options: Vec<String>) -> (PathBuf, Vec<String>) {
        let Some(u) = &mut self.uki else { return (initrd, options) };
        for s in self.steps {
            match s {
                Step::SmbiosCmdline => {
                    options.extend(extras::smbios_cmdline().iter().flat_map(|x| x.split_whitespace().map(String::from)))
                }
                Step::Extras => {
                    u.sets = extras::initrd(&u.path);
                    initrd = beside(&u.path, initrd, &u.sets);
                }
                Step::Seed | Step::Measure => {}
            }
        }
        (initrd, options)
    }

    /// It is about to boot from root `dev` on /mnt, its entry in `file`: a kernel argument for it, naming the
    /// entry whose boot was counted. A signed UKI's command line is left as it is, locked down.
    pub fn before(&self, dev: &Path, file: &Path) -> Option<String> {
        if !self.steps.contains(&Step::Seed) {
            return None;
        }
        let arg = bli::before_boot(dev, file)?;
        if self.uki.is_some() && crate::policy().locked {
            log!("Secure Boot: {arg} left out of the UKI's own command line");
            return None;
        }
        Some(arg)
    }

    /// Keeps it for [`kept`].
    pub fn keep(self) {
        *KEPT.lock().unwrap() = Some(self);
    }

    /// `kernel`, `initrd` and `cmdline` are loaded: an error refuses them.
    pub fn loaded(&self, kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
        match self.steps.contains(&Step::Measure) {
            true => measure::boot(kernel, initrd, cmdline, self.uki.as_ref()),
            false => Ok(()),
        }
    }
}

/// The entry's [`Stub`] kept, else one for a kernel typed or handed over.
pub fn kept() -> Stub {
    KEPT.lock().unwrap().take().unwrap_or(Stub { steps: OTHER, uki: None })
}

/// `initrd` with `sets`, what is beside the UKI `uki`, after it.
fn beside(uki: &Path, initrd: PathBuf, sets: &[(u32, Vec<u8>)]) -> PathBuf {
    let more: Vec<u8> = sets.iter().flat_map(|(_, b)| b.iter().copied()).collect();
    if more.is_empty() {
        return initrd;
    }
    let pad = fs::metadata(&initrd).map_or(0, |m| m.len().next_multiple_of(4) - m.len()) as usize;
    let out = Path::new(scratch::TMP).join("initrd-extras");
    match psboot_core::cpio::append_to(&initrd, &[vec![0; pad], more].concat(), &out) {
        Ok(()) => {
            log!("with the credentials and extensions beside {}", uki.display());
            out
        }
        Err(e) => {
            log!("cannot add what is beside {} ({e}); booting without it", uki.display());
            initrd
        }
    }
}
