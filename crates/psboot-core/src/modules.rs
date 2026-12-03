//! Drivers as udev would load them, for an initramfs with a kernel's
//! modules in /lib/modules: modprobe for each device's MODALIAS, now and
//! for every device that shows up later. File systems and the like the
//! kernel asks /sbin/modprobe for itself.
use crate::log;
use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

/// Loads the drivers of the devices there are, then keeps loading them
/// for new ones. Nothing without modules.alias.
pub fn autoload() {
    let rel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    if !Path::new("/lib/modules").join(rel.trim()).join("modules.alias").exists() {
        return;
    }
    // Before the walk, so a device that comes in between is not missed.
    let sock = uevents();
    coldplug();
    let Some(fd) = sock else { return log!("no uevents; drivers only for the devices there were") };
    thread::spawn(move || {
        let mut b = [0u8; 8192];
        loop {
            // The devices that came together, in one modprobe.
            let (mut aliases, mut flags) = (vec![], 0);
            loop {
                let n = unsafe { libc::recv(fd, b.as_mut_ptr().cast(), b.len(), flags) };
                match (n, io::Error::last_os_error().raw_os_error()) {
                    (1.., _) => aliases.extend(added(&b[..n as usize]).map(String::from)),
                    (0, _) => {}
                    (_, Some(libc::EAGAIN)) if flags != 0 => break,
                    (_, Some(libc::EINTR)) => continue,
                    // Events were lost: the devices there are, again.
                    (_, Some(libc::ENOBUFS)) => coldplug(),
                    (_, e) => return log!("uevents: error {e:?}; no drivers for new devices"),
                }
                flags = libc::MSG_DONTWAIT;
            }
            aliases.sort();
            aliases.dedup();
            modprobe(&aliases);
        }
    });
}

/// Loads the drivers of the devices there are, as after a plugin brought more.
pub fn coldplug() {
    let mut aliases = vec![];
    walk(Path::new("/sys/devices"), &mut aliases);
    aliases.sort();
    aliases.dedup();
    modprobe(&aliases);
}

/// The kernel's uevents.
fn uevents() -> Option<libc::c_int> {
    let fd =
        unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT) };
    let mut a: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    a.nl_family = libc::AF_NETLINK as _;
    a.nl_groups = 1;
    let len = size_of::<libc::sockaddr_nl>() as _;
    (fd >= 0 && unsafe { libc::bind(fd, (&raw const a).cast(), len) } == 0).then_some(fd)
}

/// MODALIAS of an "add" uevent.
fn added(msg: &[u8]) -> Option<&str> {
    let mut f = msg.split(|&c| c == 0).filter_map(|f| std::str::from_utf8(f).ok());
    f.next()?.starts_with("add@").then(|| f.find_map(|kv| kv.strip_prefix("MODALIAS=")))?
}

fn walk(dir: &Path, out: &mut Vec<String>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            walk(&e.path(), out);
        } else if e.file_name() == "modalias"
            && let Ok(a) = fs::read_to_string(e.path())
        {
            out.extend(a.lines().filter(|a| !a.is_empty()).map(String::from));
        }
    }
}

/// Quietly: most aliases have no driver.
pub fn modprobe(names: &[impl AsRef<str>]) {
    if !names.is_empty() {
        let names = names.iter().map(AsRef::as_ref);
        Command::new("modprobe").args(["-q", "-a"]).args(names).stderr(Stdio::null()).status().ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uevent() {
        let add = b"add@/devices/pci0000:00/0000:00:04.0\0ACTION=add\0SUBSYSTEM=pci\0MODALIAS=pci:v00001B36d00000010\0SEQNUM=9\0";
        assert_eq!(added(add), Some("pci:v00001B36d00000010"));
        assert_eq!(added(b"remove@/devices/x\0ACTION=remove\0MODALIAS=pci:v1\0"), None);
        assert_eq!(added(b"add@/devices/x\0ACTION=add\0SUBSYSTEM=block\0"), None);
    }
}
