//! Files of a root, found as the root itself sees them: no link and no `..` leads out of it.
use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Where `rel` is in the root mounted on `root`, found by openat2 with RESOLVE_IN_ROOT, which follows links and
/// `..` as if `root` were `/`: `root` joined with a path through no link, which any open of it then reaches. On
/// a kernel without openat2, an error when they lead out.
pub fn real(root: &Path, rel: impl AsRef<Path>) -> io::Result<PathBuf> {
    let rel = relative(rel.as_ref());
    let dir = dir(root)?;
    let (top, at) = match openat2(&dir, rel, libc::O_PATH) {
        // Without /proc, as a kernel without openat2.
        Ok(f) => fd_path(&dir).and_then(|t| Ok((t, fd_path(&f)?))).or_else(|_| checked(root, rel))?,
        Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => checked(root, rel)?,
        Err(e) => return Err(e),
    };
    let rest = at.strip_prefix(&top).map_err(|_| out(root, rel))?;
    Ok(root.join(rest))
}

fn relative(p: &Path) -> &Path {
    p.strip_prefix("/").unwrap_or(p)
}

fn dir(root: &Path) -> io::Result<File> {
    File::options().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC).open(root)
}

fn openat2(dir: &File, rel: &Path, flags: i32) -> io::Result<File> {
    let name = CString::new(rel.as_os_str().as_bytes())?;
    // open_how is non_exhaustive: a struct of zeroes, then its fields.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS;
    let size = size_of::<libc::open_how>();
    let fd = unsafe { libc::syscall(libc::SYS_openat2, dir.as_raw_fd(), name.as_ptr(), &raw const how, size) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

/// The path the kernel has for an open file.
fn fd_path(f: &File) -> io::Result<PathBuf> {
    fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd()))
}

/// Without openat2: the root and `rel` in it, every link followed, and an error when that leads out of it.
fn checked(root: &Path, rel: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let top = root.canonicalize()?;
    let at = root.join(rel).canonicalize()?;
    if at.starts_with(&top) { Ok((top, at)) } else { Err(out(root, rel)) }
}

fn out(root: &Path, rel: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, format!("{} leads out of {}", rel.display(), root.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn never_out_of_the_root() {
        let d = std::env::temp_dir().join(format!("psboot-rooted-{}", std::process::id()));
        let (root, outside) = (d.join("root"), d.join("outside"));
        fs::create_dir_all(root.join("boot")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), "S").unwrap();
        fs::write(root.join("boot/vmlinuz-1"), "K").unwrap();
        symlink(outside.join("secret"), root.join("boot/abs")).unwrap();
        symlink("../../outside/secret", root.join("boot/up")).unwrap();
        symlink(&outside, root.join("boot/dir")).unwrap();
        // An absolute link is the root's own path.
        symlink("/boot/vmlinuz-1", root.join("vmlinuz")).unwrap();
        for out in ["boot/abs", "boot/up", "boot/dir/secret", "boot/../../outside/secret"] {
            assert!(real(&root, out).is_err(), "{out}");
            assert!(checked(&root, Path::new(out)).is_err(), "{out}, without openat2");
        }
        assert_eq!(fs::read_to_string(root.join("boot/abs")).unwrap(), "S", "as a plain open has it");
        assert_eq!(real(&root, "/vmlinuz").unwrap(), root.join("boot/vmlinuz-1"));
        assert_eq!(real(&root, "boot/../boot/vmlinuz-1").unwrap(), root.join("boot/vmlinuz-1"));
        fs::remove_dir_all(d).unwrap();
    }
}
