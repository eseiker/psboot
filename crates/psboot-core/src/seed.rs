//! systemd-boot's random seed: `loader/random-seed` mixed into the kernel's pool with LoaderSystemToken and
//! replaced before the next kernel starts. A seed file marked read-only is neither used nor replaced.
use crate::efivar;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

/// The size of the seed written, and the least one used: systemd-boot's.
const SIZE: usize = 32;
/// The largest seed file systemd-boot reads.
const MAX: u64 = 32 << 10;
/// RNDADDENTROPY: bytes with the bits of entropy they hold.
const ADD_ENTROPY: libc::c_ulong = 0x4008_5203;
/// The most bits a seed is credited with.
const CREDIT: usize = 256;

/// Uses and replaces the seed on the partition whose top is `top`, mounted writable; creates one where its
/// `loader` directory is and there is none. Whether the kernel got one (true) or one was made (false).
///
/// As systemd-boot, which needs either the firmware's RNG or a system token: when the kernel's pool is not
/// ready yet, only a machine with a LoaderSystemToken of 32 bytes or more uses the seed, so that a disk image
/// copied to many machines does not seed them all alike.
pub fn refresh(top: &Path) -> io::Result<Option<bool>> {
    let file = top.join("loader/random-seed");
    let old = match fs::symlink_metadata(&file) {
        Ok(m) if !m.is_file() || m.permissions().readonly() => return Ok(None),
        Ok(m) if m.len() > MAX => return Err(io::Error::other(format!("a seed of more than {MAX} bytes"))),
        // A short one is from a boot that stopped while it was written: as if there were none.
        Ok(_) => Some(crate::read_file(&file, MAX)?).filter(|s| s.len() >= SIZE),
        Err(e) if e.kind() == io::ErrorKind::NotFound && top.join("loader").is_dir() => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let token = efivar::there()
        .then(|| fs::read(efivar::path(&efivar::loader("LoaderSystemToken"))).ok())
        .flatten()
        .and_then(|t| t.get(4..).map(<[u8]>::to_vec))
        .unwrap_or_default();
    if !pool_ready() && token.len() < SIZE {
        return Ok(None);
    }
    let random = File::options().write(true).open("/dev/urandom")?;
    (&random).write_all(&token)?;
    if let Some(old) = &old {
        add(&random, old, trusted(&crate::kernel_cmdline()))?;
    }
    // Replaced before the kernel that uses it starts: a boot that fails does not see it again.
    let mut new = [0u8; SIZE];
    getrandom(&mut new)?;
    let mut f = File::options().write(true).create(true).truncate(true).open(&file)?;
    f.write_all(&new)?;
    f.sync_all()?;
    Ok(Some(old.is_some()))
}

/// Whether the kernel's pool is initialized: getrandom() would not block.
fn pool_ready() -> bool {
    let mut b = [0u8; 1];
    unsafe { libc::getrandom(b.as_mut_ptr().cast(), 1, libc::GRND_NONBLOCK) == 1 }
}

/// Mixes `seed` into the pool; when `credit`, credited as the kernel credits a boot loader's.
fn add(mut random: &File, seed: &[u8], credit: bool) -> io::Result<()> {
    if !credit {
        return random.write_all(seed);
    }
    let mut req = Vec::with_capacity(8 + seed.len());
    let bits = (seed.len() * 8).min(CREDIT) as i32;
    req.extend(bits.to_ne_bytes());
    req.extend((seed.len() as i32).to_ne_bytes());
    req.extend(seed);
    if unsafe { libc::ioctl(random.as_raw_fd(), ADD_ENTROPY as _, req.as_ptr()) } == 0 {
        return Ok(());
    }
    // Without the right to credit it: mixed in all the same.
    random.write_all(seed)
}

/// Whether the kernel credits a boot loader's seed: its command line's last `random.trust_bootloader=` that it
/// reads (kstrtobool), else its default, yes.
fn trusted(cmdline: &str) -> bool {
    let words = cmdline.split_whitespace().take_while(|w| *w != "--");
    words.filter_map(|w| w.strip_prefix("random.trust_bootloader=")).filter_map(kstrtobool).last().unwrap_or(true)
}

fn kstrtobool(v: &str) -> Option<bool> {
    match v.as_bytes() {
        [b'y' | b'Y' | b't' | b'T' | b'1', ..] | [b'o' | b'O', b'n' | b'N', ..] => Some(true),
        [b'n' | b'N' | b'f' | b'F' | b'0', ..] | [b'o' | b'O', b'f' | b'F', ..] => Some(false),
        _ => None,
    }
}

pub(crate) fn getrandom(b: &mut [u8]) -> io::Result<()> {
    let n = unsafe { libc::getrandom(b.as_mut_ptr().cast(), b.len(), 0) };
    if n == b.len() as isize { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_and_left_alone() {
        let d = std::env::temp_dir().join(format!("psboot-seed-{}", std::process::id()));
        let seed = d.join("loader/random-seed");
        assert_eq!(refresh(&d).unwrap(), None, "no partition there");
        fs::create_dir_all(d.join("loader")).unwrap();
        assert_eq!(refresh(&d).unwrap(), Some(false), "made, nothing used");
        let first = fs::read(&seed).unwrap();
        assert_eq!(first.len(), SIZE);
        assert_eq!(refresh(&d).unwrap(), Some(true));
        let second = fs::read(&seed).unwrap();
        assert!(second.len() == SIZE && second != first);
        fs::write(&seed, b"short").unwrap();
        assert_eq!(refresh(&d).unwrap(), Some(false), "too short to be used");
        assert_eq!(fs::read(&seed).unwrap().len(), SIZE);
        let mut p = fs::metadata(&seed).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&seed, p).unwrap();
        let kept = fs::read(&seed).unwrap();
        assert_eq!(refresh(&d).unwrap(), None);
        assert_eq!(fs::read(&seed).unwrap(), kept);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn credited_unless_the_kernel_is_told_not_to() {
        assert!(trusted("") && trusted("quiet random.trust_bootloader=on"));
        assert!(!trusted("random.trust_bootloader=off") && !trusted("random.trust_bootloader=N quiet"));
        assert!(!trusted("random.trust_bootloader=1 random.trust_bootloader=0"));
        // A value the kernel cannot read changes nothing; after -- the words are init's.
        assert!(!trusted("random.trust_bootloader=0 random.trust_bootloader=x random.trust_bootloader"));
        assert!(trusted("-- random.trust_bootloader=0"));
    }
}
