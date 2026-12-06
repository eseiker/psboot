//! The /init of the initrd the bootc plugin builds: loads the modules it brought, mounts /root.squashfs (the
//! image) read-only under an overlay in memory, and starts the image's init there; a user or root's password first,
//! when psboot was asked for them.
use psboot_core::disk;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;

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
/// it the image is left as it is: its own first boot setup makes the user.
fn login(t: &str) -> io::Result<()> {
    for l in t.lines() {
        match l.split_whitespace().collect::<Vec<_>>()[..] {
            ["user", name, hash] if valid_name(name) && valid_hash(hash) => user(name, hash)?,
            ["root", hash] if valid_hash(hash) => password("root", hash)?,
            // agetty logs in without a password; root's stays as the image has it.
            ["autologin"] => autologin()?,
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
fn password(who: &str, hash: &str) -> io::Result<()> {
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
    write(SHADOW, &t)
}

/// A user of its own group, an administrator (wheel or sudo, whichever the image has), with a home from /etc/skel.
fn user(name: &str, hash: &str) -> io::Result<()> {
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
        let mut g = lines("/etc/group");
        g.push(format!("{name}:x:{id}:"));
        write("/etc/group", &g)?;
        for f in ["/etc/group", "/usr/lib/group"] {
            let mut g = lines(f);
            for l in g.iter_mut().filter(|l| l.starts_with("wheel:") || l.starts_with("sudo:")) {
                let sep = if l.ends_with(':') { "" } else { "," };
                *l = format!("{l}{sep}{name}");
            }
            if Path::new(f).exists() {
                write(f, &g)?;
            }
        }
        let home = format!("/home/{name}");
        fs::create_dir_all(&home)?;
        for e in fs::read_dir("/etc/skel").into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_file()) {
                let _ = fs::copy(e.path(), Path::new(&home).join(e.file_name()));
            }
        }
        for e in fs::read_dir(&home)?.flatten().map(|e| e.path()).chain([home.clone().into()]) {
            std::os::unix::fs::chown(&e, Some(id), Some(id))?;
        }
        fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }
    password(name, hash)
}

/// Root logged in on the consoles.
fn autologin() -> io::Result<()> {
    for g in ["getty", "serial-getty"] {
        let d = format!("/etc/systemd/system/{g}@.service.d");
        fs::create_dir_all(&d)?;
        let exec = "-/sbin/agetty --autologin root --noclear --keep-baud 115200,57600,38400,9600 - $TERM";
        fs::write(format!("{d}/psboot.conf"), format!("[Service]\nExecStart=\nExecStart={exec}\n"))?;
    }
    Ok(())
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
    // switch_root: the overlay becomes /. What stays in the initrd's memory is the image itself.
    let _ = fs::remove_file("/init");
    let _ = fs::remove_dir_all("/lib");
    std::env::set_current_dir("/sysroot")?;
    mount(".", "/", "", libc::MS_MOVE, None)?;
    if unsafe { libc::chroot(c".".as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    std::env::set_current_dir("/")?;
    if let Err(e) = login(&asked) {
        eprintln!("psboot-live: {e}");
    }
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
