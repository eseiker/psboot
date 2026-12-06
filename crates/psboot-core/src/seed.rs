//! systemd-boot's random seed: `loader/random-seed` at the top of the boot partition, mixed into the kernel's
//! pool with the machine's LoaderSystemToken, then replaced before it is used, so no two boots see the same
//! one. The kernel psboot starts gets its own seed from that pool (kexec_file_load gives it one). A seed file
//! marked read-only is left alone and not used, as systemd-boot does.
use crate::efivar;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

/// The size of the seed written; systemd-boot's.
const SIZE: usize = 32;

/// RNDADDENTROPY: bytes with the bits of entropy they hold.
const ADD_ENTROPY: libc::c_ulong = 0x4008_5203;

/// Uses and replaces the seed on the partition whose top is `top`, mounted writable; creates one where its
/// `loader` directory is and there is none. Whether the kernel got one (true) or one was made (false).
pub fn refresh(top: &Path) -> io::Result<Option<bool>> {
    let file = top.join("loader/random-seed");
    let old = match fs::symlink_metadata(&file) {
        Ok(m) if !m.is_file() || m.permissions().readonly() => return Ok(None),
        Ok(_) => Some(crate::read_file(&file, 1 << 20)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound && top.join("loader").is_dir() => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let token = efivar::there().then(|| fs::read(efivar::path(&efivar::loader("LoaderSystemToken"))).ok()).flatten();
    let random = File::options().write(true).open("/dev/urandom")?;
    // The token tells this machine's seed from an image's copy; it is not secret enough to count.
    if let Some(t) = token.as_ref().and_then(|t| t.get(4..)) {
        (&random).write_all(t)?;
    }
    if let Some(old) = &old {
        add(&random, old)?;
    }
    // Replaced before the kernel that uses it starts: a boot that fails does not see it again.
    let mut new = [0u8; SIZE];
    getrandom(&mut new)?;
    let mut f = File::options().write(true).create(true).truncate(true).open(&file)?;
    f.write_all(&new)?;
    f.sync_all()?;
    Ok(Some(old.is_some()))
}

/// Mixes `seed` into the pool, crediting it: as the kernel credits a boot loader's.
fn add(random: &File, seed: &[u8]) -> io::Result<()> {
    let seed = &seed[..seed.len().min(512)];
    let mut req = Vec::with_capacity(8 + seed.len());
    let bits = (seed.len() * 8).min(256) as i32;
    req.extend(bits.to_ne_bytes());
    req.extend((seed.len() as i32).to_ne_bytes());
    req.extend(seed);
    if unsafe { libc::ioctl(random.as_raw_fd(), ADD_ENTROPY as _, req.as_ptr()) } == 0 {
        return Ok(());
    }
    // Without the right to credit it: mixed in all the same.
    let mut w = random;
    w.write_all(seed)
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
        assert_eq!(refresh(&d).unwrap(), None, "no partition there");
        fs::create_dir_all(d.join("loader")).unwrap();
        assert_eq!(refresh(&d).unwrap(), Some(false), "made, nothing used");
        let first = fs::read(d.join("loader/random-seed")).unwrap();
        assert_eq!(first.len(), SIZE);
        assert_eq!(refresh(&d).unwrap(), Some(true));
        let second = fs::read(d.join("loader/random-seed")).unwrap();
        assert!(second.len() == SIZE && second != first);
        let mut p = fs::metadata(d.join("loader/random-seed")).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(d.join("loader/random-seed"), p).unwrap();
        assert_eq!(refresh(&d).unwrap(), None);
        assert_eq!(fs::read(d.join("loader/random-seed")).unwrap(), second);
        fs::remove_dir_all(d).unwrap();
    }
}
