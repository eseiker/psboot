//! /init of the bootc plugin's live initrd: loads its modules, mounts /root.squashfs under an overlay in memory,
//! loads the image's SELinux policy, sets up the logins psboot was asked for (labelled), and starts the image's init.
use psboot_core::disk;
use psboot_selinux::{Kind, Labels};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

const SHADOW: &str = "/etc/shadow";

fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

fn mount(what: &str, at: &str, kind: &str, flags: libc::c_ulong, data: Option<&str>) -> io::Result<()> {
    let _ = fs::create_dir_all(at);
    let data = data.map(c);
    let d = data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr().cast());
    if unsafe { libc::mount(c(what).as_ptr(), c(at).as_ptr(), c(kind).as_ptr(), flags, d) } < 0 {
        let e = io::Error::last_os_error();
        return Err(io::Error::new(e.kind(), format!("mount {what} on {at}: {e}")));
    }
    Ok(())
}

/// A module file; compressed ones the kernel decompresses (MODULE_INIT_COMPRESSED_FILE).
fn load(p: &Path) -> io::Result<()> {
    let f = fs::File::open(p)?;
    let compressed = [".xz", ".zst", ".gz"].iter().any(|z| p.as_os_str().as_bytes().ends_with(z.as_bytes()));
    let flags = if compressed { 4 } else { 0 };
    let fd = std::os::fd::AsRawFd::as_raw_fd(&f);
    if unsafe { libc::syscall(libc::SYS_finit_module, fd, c"".as_ptr(), flags) } < 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EEXIST) {
            return Err(io::Error::new(e.kind(), format!("{}: {e}", p.display())));
        }
    }
    Ok(())
}

/// What the bootc plugin's /login asks for, one a line: `user <name> <hash>`, `root <hash>`, `autologin`. Without
/// it the image is left as it is: its own first boot setup makes the user. What it made or changed goes to `made`.
fn login(t: &str, made: &mut Vec<PathBuf>) -> io::Result<()> {
    for l in t.lines() {
        match l.split_whitespace().collect::<Vec<_>>()[..] {
            ["user", name, hash] if valid_name(name) && valid_hash(hash) => user(name, hash, made)?,
            ["root", hash] if valid_hash(hash) => password("root", hash, made)?,
            // agetty logs in without a password; root's stays as the image has it.
            ["autologin"] => autologin(made)?,
            [] => {}
            // Not shown: it may hold a hash.
            _ => eprintln!("psboot-live: a line of /login ignored"),
        }
    }
    Ok(())
}

/// A name useradd takes by default: `[a-z_][a-z0-9_-]*`, 32 at most.
fn valid_name(n: &str) -> bool {
    let mut b = n.bytes();
    n.len() <= 32
        && b.next().is_some_and(|c| c.is_ascii_lowercase() || c == b'_')
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

/// A field of /etc/shadow: no separator, no control characters.
fn valid_hash(h: &str) -> bool {
    !h.contains(':') && !h.chars().any(char::is_control)
}

fn lines(f: &str) -> Vec<String> {
    fs::read_to_string(f).unwrap_or_default().lines().map(String::from).collect()
}

fn write(f: &str, lines: &[String]) -> io::Result<()> {
    fs::write(f, lines.join("\n") + "\n")
}

/// `who`'s password hash in /etc/shadow, which is made only root's if the image has none.
fn password(who: &str, hash: &str, made: &mut Vec<PathBuf>) -> io::Result<()> {
    if !Path::new(SHADOW).exists() {
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(SHADOW)?;
    }
    let mut t = lines(SHADOW);
    match t.iter_mut().find(|l| l.split(':').next() == Some(who)) {
        Some(l) => {
            let mut f: Vec<&str> = l.split(':').collect();
            if f.len() > 1 {
                f[1] = hash;
            }
            *l = f.join(":");
        }
        None => t.push(format!("{who}:{hash}::0:99999:7:::")),
    }
    made.push(SHADOW.into());
    write(SHADOW, &t)
}

/// A user of its own group, an administrator (wheel or sudo, whichever the image has), with a home from /etc/skel.
fn user(name: &str, hash: &str, made: &mut Vec<PathBuf>) -> io::Result<()> {
    let files = ["/etc/passwd", "/usr/lib/passwd", "/etc/group", "/usr/lib/group"];
    let all: Vec<String> = files.iter().flat_map(|f| lines(f)).collect();
    let field = |l: &String, i: usize| l.split(':').nth(i).map(String::from);
    if !all.iter().any(|l| field(l, 0).as_deref() == Some(name)) {
        let used: Vec<u32> = all.iter().filter_map(|l| field(l, 2)?.parse().ok()).collect();
        let id = (1000..60000).find(|i| !used.contains(i)).unwrap_or(60000);
        let shell = if Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" };
        let mut p = lines("/etc/passwd");
        p.push(format!("{name}:x:{id}:{id}::/home/{name}:{shell}"));
        write("/etc/passwd", &p)?;
        made.push("/etc/passwd".into());
        let mut g = lines("/etc/group");
        g.push(format!("{name}:x:{id}:"));
        write("/etc/group", &g)?;
        made.push("/etc/group".into());
        for f in ["/etc/group", "/usr/lib/group"] {
            let mut g = lines(f);
            for l in g.iter_mut().filter(|l| l.starts_with("wheel:") || l.starts_with("sudo:")) {
                let sep = if l.ends_with(':') { "" } else { "," };
                *l = format!("{l}{sep}{name}");
            }
            if Path::new(f).exists() {
                write(f, &g)?;
                made.push(f.into());
            }
        }
        let home = format!("/home/{name}");
        mkdirs(&home, made)?;
        for e in fs::read_dir("/etc/skel").into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_file()) {
                let to = Path::new(&home).join(e.file_name());
                if fs::copy(e.path(), &to).is_ok() {
                    made.push(to);
                }
            }
        }
        for e in fs::read_dir(&home)?.flatten().map(|e| e.path()).chain([home.clone().into()]) {
            std::os::unix::fs::chown(&e, Some(id), Some(id))?;
        }
        fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }
    password(name, hash, made)
}

/// Root logged in on the consoles.
fn autologin(made: &mut Vec<PathBuf>) -> io::Result<()> {
    for g in ["getty", "serial-getty"] {
        let d = format!("/etc/systemd/system/{g}@.service.d");
        mkdirs(&d, made)?;
        let exec = "-/sbin/agetty --autologin root --noclear --keep-baud 115200,57600,38400,9600 - $TERM";
        fs::write(format!("{d}/psboot.conf"), format!("[Service]\nExecStart=\nExecStart={exec}\n"))?;
        made.push(format!("{d}/psboot.conf").into());
    }
    Ok(())
}

/// `d` with its parents; the ones it made go to `made`, by their real paths (/home may be a link to /var/home).
fn mkdirs(d: &str, made: &mut Vec<PathBuf>) -> io::Result<()> {
    let new: Vec<&Path> = Path::new(d).ancestors().take_while(|a| !a.exists()).collect();
    fs::create_dir_all(d)?;
    made.extend(new.iter().filter_map(|a| fs::canonicalize(a).ok()));
    Ok(())
}

/// The image's SELinux policy loaded by its own load_policy, when the kernel has SELinux and the image does not turn
/// it off: then the overlay keeps the labels the bootc plugin gave the image's files, and what is new in memory can
/// be labelled. Returns the labels for that. Its init is left to leave the kernel's context: systemd loads the policy
/// again on any boot and moves to the context its file's label gives, whatever the policy calls it.
fn selinux(cmdline: &str) -> Option<Labels> {
    let kernel = fs::read_to_string("/proc/filesystems").unwrap_or_default().contains("selinuxfs");
    if !kernel || cmdline.split_whitespace().any(|w| w == "selinux=0") {
        return None;
    }
    let p = match psboot_selinux::policy(&mut |p| fs::read(Path::new("/").join(p)).ok()) {
        Ok(Some(p)) if p.mode != "disabled" => p,
        Ok(_) => return None,
        Err(e) => {
            eprintln!("psboot-live: SELinux: {e}");
            return None;
        }
    };
    let _ = mount("selinuxfs", "/sys/fs/selinux", "selinuxfs", libc::MS_NOSUID | libc::MS_NOEXEC, None);
    let Some(load) = ["/usr/sbin/load_policy", "/sbin/load_policy"].into_iter().find(|l| Path::new(l).exists()) else {
        eprintln!("psboot-live: SELinux: no load_policy in the image");
        return None;
    };
    match std::process::Command::new(load).arg("-i").status() {
        Ok(s) if s.success() => {
            eprintln!("psboot-live: SELinux policy {} loaded", p.name);
            Some(p.labels)
        }
        Ok(s) => {
            eprintln!("psboot-live: SELinux: {load} -i: {s}");
            None
        }
        Err(e) => {
            eprintln!("psboot-live: SELinux: {load}: {e}");
            None
        }
    }
}

/// `p` labelled as the image's file contexts say, by the real path of its directory as restorecon does.
fn relabel(l: &Labels, p: &Path) {
    let real = match (p.parent().and_then(|d| fs::canonicalize(d).ok()), p.file_name()) {
        (Some(d), Some(n)) => d.join(n),
        _ => p.to_path_buf(),
    };
    let Ok(m) = fs::symlink_metadata(&real) else { return };
    let Some(context) = real.to_str().and_then(|r| l.lookup(r, Kind::of(m.mode()))) else { return };
    let (path, value) = (CString::new(real.as_os_str().as_bytes()).unwrap_or_default(), c(context));
    let value = value.as_bytes_with_nul();
    let name = c(psboot_selinux::XATTR);
    if unsafe { libc::lsetxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0) } < 0 {
        eprintln!("psboot-live: SELinux: {}: {}", real.display(), io::Error::last_os_error());
    }
}

/// The paths of what is in the overlay's upper directory `dir` (at `at` in the overlay).
fn upper(dir: &Path, at: &str, out: &mut Vec<PathBuf>) {
    out.push(if at.is_empty() { "/".into() } else { at.into() });
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = format!("{at}/{}", e.file_name().to_string_lossy());
        match e.file_type() {
            Ok(t) if t.is_dir() => upper(&e.path(), &p, out),
            _ => out.push(p.into()),
        }
    }
}

fn run() -> io::Result<std::convert::Infallible> {
    mount("devtmpfs", "/dev", "devtmpfs", 0, None)?;
    mount("proc", "/proc", "proc", 0, None)?;
    mount("sysfs", "/sys", "sysfs", 0, None)?;
    for m in fs::read_to_string("/lib/modules/order").unwrap_or_default().lines().filter(|m| !m.is_empty()) {
        // The image may boot without it (a driver for hardware that is not there).
        if let Err(e) = load(&Path::new("/lib/modules").join(m)) {
            eprintln!("psboot-live: {e}");
        }
    }
    let (dev, open) = disk::loop_device(Path::new("/root.squashfs"))?;
    mount(&dev.display().to_string(), "/lower", "squashfs", libc::MS_RDONLY, None)?;
    drop(open);
    mount("tmpfs", "/rw", "tmpfs", 0, Some("mode=0755"))?;
    fs::create_dir_all("/rw/upper")?;
    fs::create_dir_all("/rw/work")?;
    mount("overlay", "/sysroot", "overlay", 0, Some("lowerdir=/lower,upperdir=/rw/upper,workdir=/rw/work"))?;
    // Read before it is out of reach, and gone from memory.
    let asked = fs::read_to_string("/login").unwrap_or_default();
    let _ = fs::remove_file("/login");
    // The kernel keeps init= to itself; what it passes on are /init's arguments.
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let wanted = cmdline.split_whitespace().rev().find_map(|w| w.strip_prefix("init=")).map(String::from);
    for d in ["dev", "proc", "sys"] {
        mount(&format!("/{d}"), &format!("/sysroot/{d}"), "", libc::MS_MOVE, None)?;
    }
    // Made before any policy could label it: the overlay's root among it.
    let mut early = vec![];
    upper(Path::new("/rw/upper"), "", &mut early);
    // switch_root: the overlay becomes /. What stays in the initrd's memory is the image itself.
    let _ = fs::remove_file("/init");
    let _ = fs::remove_dir_all("/lib");
    std::env::set_current_dir("/sysroot")?;
    mount(".", "/", "", libc::MS_MOVE, None)?;
    if unsafe { libc::chroot(c".".as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    std::env::set_current_dir("/")?;
    let labels = selinux(&cmdline);
    let label = |paths: &[PathBuf]| paths.iter().for_each(|p| labels.iter().for_each(|l| relabel(l, p)));
    label(&early);
    let mut made = vec![];
    if let Err(e) = login(&asked, &mut made) {
        eprintln!("psboot-live: {e}");
    }
    label(&made);
    let init = match wanted {
        Some(i) => i,
        None => ["/sbin/init", "/usr/lib/systemd/systemd"]
            .into_iter()
            .find(|i| Path::new(i).exists())
            .ok_or_else(|| io::Error::other("no /sbin/init in the image"))?
            .to_string(),
    };
    let e = std::process::Command::new(&init).arg0(&init).args(std::env::args_os().skip(1)).exec();
    Err(io::Error::new(e.kind(), format!("{init}: {e}")))
}

fn main() {
    let Err(e) = run();
    eprintln!("psboot-live: {e}");
    // The first process must not end.
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_hashes() {
        assert!(valid_name("core") && valid_name("_a-1") && valid_name(&"a".repeat(32)));
        for bad in ["", "Root", "1a", "a:b", "../x", "a b", &"a".repeat(33)] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(valid_hash("$6$salt$hash") && !valid_hash("x:0:0") && !valid_hash("x\ny"));
    }
}
