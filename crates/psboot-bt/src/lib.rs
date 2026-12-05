//! A Bluetooth game pad for the menu, without bluetoothd: the link keys go
//! to the kernel over the management socket, the adapter takes
//! connections, and the pad's two HID channels go to hidp, where its HID
//! driver picks it up. The pad connects on its own when it is woken, as to
//! any host that has its keys.
mod hid;
mod keys;
mod kmsg;
mod sdp;
mod sock;
mod trace;
mod usb;

pub use keys::{Key, hex, show};
pub use kmsg::Kmsg;
pub use trace::trace;

use hid::add;
use sdp::sdp_server;
use sock::{Mgmt, accept, encrypted, listen, recv};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use trace::{monitor, note};

const PSM_CTRL: u16 = 0x11;
const PSM_INTR: u16 = 0x13;

static STATUS: Mutex<String> = Mutex::new(String::new());
/// Pads that may connect, the ones with pairings: their addresses and names.
static PEERS: Mutex<Vec<([u8; 6], String)>> = Mutex::new(vec![]);
/// Pads connected now.
static PADS: Mutex<Vec<[u8; 6]>> = Mutex::new(vec![]);

/// For the menu: what Bluetooth is doing.
pub fn status() -> String {
    STATUS.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Whether the last attempt went wrong; the menu then shows the trace.
static FAILED: AtomicBool = AtomicBool::new(false);

pub fn failed() -> bool {
    FAILED.load(Ordering::Relaxed)
}

fn set(s: String) {
    if let Ok(mut st) = STATUS.lock() {
        *st = s;
    }
}

fn fail(s: String) {
    FAILED.store(true, Ordering::Relaxed);
    set(s);
}

/// Lets paired pads connect, in the background, until the kexec.
/// `load` loads the adapter's driver; it returns the modules that failed.
pub fn start<F: Fn() -> Vec<String> + Send + Copy + 'static>(keys: Vec<Key>, load: F) {
    *PEERS.lock().unwrap() = keys.iter().map(|k| (k.peer, k.name.clone())).collect();
    thread::spawn(move || {
        set("ending links left on the adapter".into());
        drop_links();
        set("loading the driver".into());
        let failed = load();
        if !failed.is_empty() {
            fail(format!("could not load {}", failed.join(", ")));
        }
        if let Err(e) = run(&keys, load) {
            fail(format!("{e}"));
        }
    });
}

/// What was on the adapter before its driver came, for the menu.
static BEFORE: Mutex<String> = Mutex::new(String::new());

pub fn before() -> String {
    BEFORE.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Ends the links that what ran before left on an adapter that no driver has yet ([`usb::drop_links`]). The
/// adapter may take a while to show up on its USB bus.
fn drop_links() {
    let t = Instant::now();
    let what = loop {
        let seen = usb::interfaces(Path::new("/sys"));
        if let Some(s) = seen.iter().find(|s| s.driver.is_none()) {
            break match usb::drop_links(&s.hci) {
                None => format!("{}: the adapter did not answer", s.name),
                Some(up) if up.is_empty() => format!("{}: no links", s.name),
                Some(up) => format!(
                    "{}: ended {}",
                    s.name,
                    up.iter().map(|h| format!("{h:#05x}")).collect::<Vec<_>>().join(", ")
                ),
            };
        }
        if let Some(s) = seen.first() {
            break format!("{} already has {}", s.name, s.driver.as_deref().unwrap_or("?"));
        }
        if t.elapsed() > Duration::from_secs(10) {
            break format!("no USB Bluetooth interface after 10 s; USB devices: {}", usb::ids(Path::new("/sys")));
        }
        sleep(Duration::from_millis(250));
    };
    if let Ok(mut b) = BEFORE.lock() {
        *b = format!("before the driver: {what} ({:.1} s)", t.elapsed().as_secs_f32());
    }
}

/// How many pads have pairings.
pub fn paired() -> usize {
    PEERS.lock().map_or(0, |p| p.len())
}

/// How many pads are connected.
pub fn pads() -> usize {
    PADS.lock().map_or(0, |p| p.len())
}

/// The adapter's address.
fn address(m: &Mgmt, index: u16) -> Option<[u8; 6]> {
    m.cmd(0x0004, index, &[]).ok()?.get(..6)?.try_into().ok()
}

fn adapter() -> io::Result<(Mgmt, u16)> {
    let m = Mgmt::open()?;
    let l = m.cmd(0x0003, 0xffff, &[])?; // Read Index List
    match l.get(..4) {
        Some([n0, n1, i0, i1]) if [*n0, *n1] != [0, 0] => Ok((m, u16::from_le_bytes([*i0, *i1]))),
        _ => Err(io::Error::other("no adapter")),
    }
}

const USBDEVFS_RESET: libc::Ioctl = 0x5514;

/// The USB Bluetooth adapters under `sys` (/sys), by bus and device number: the devices with an interface that
/// btusb drives or that is an HCI one by its class (e0/01/01).
fn adapters(sys: &Path) -> BTreeSet<(u32, u32)> {
    let devices = sys.join("bus/usb/devices");
    let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let mut found = BTreeSet::new();
    for i in fs::read_dir(&devices).into_iter().flatten().flatten() {
        let name = i.file_name().to_string_lossy().into_owned();
        // An interface is <device>:<configuration>.<interface>.
        let Some((dev, _)) = name.split_once(':') else { continue };
        let class = ["bInterfaceClass", "bInterfaceSubClass", "bInterfaceProtocol"].map(|f| read(i.path().join(f)));
        let btusb = fs::read_link(i.path().join("driver")).is_ok_and(|d| d.ends_with("btusb"));
        let number = |f: &str| read(devices.join(dev).join(f)).parse::<u32>();
        if (btusb || class == ["e0", "01", "01"])
            && let (Ok(bus), Ok(dev)) = (number("busnum"), number("devnum"))
        {
            found.insert((bus, dev));
        }
    }
    found
}

/// A USB port reset of each of `adapters`.
fn usb_reset(adapters: &BTreeSet<(u32, u32)>) {
    for (bus, dev) in adapters {
        if let Ok(f) = fs::OpenOptions::new().write(true).open(format!("/dev/bus/usb/{bus:03}/{dev:03}")) {
            unsafe { libc::ioctl(f.as_raw_fd(), USBDEVFS_RESET) };
        }
    }
}

/// Powers the adapters off before a kexec: the chip's shutdown leaves it
/// clean for the next kernel, and a connected pad lets go.
pub fn stop() {
    let Ok(m) = Mgmt::open() else { return };
    let Ok(l) = m.cmd(0x0003, 0xffff, &[]) else {
        return;
    };
    let n = l.get(..2).map_or(0, |x| u16::from_le_bytes([x[0], x[1]])) as usize;
    for i in l.get(2..2 + 2 * n).unwrap_or_default().chunks(2) {
        let _ = m.cmd(0x0005, u16::from_le_bytes([i[0], i[1]]), &[0]);
    }
}

/// Set Default System Configuration: interlaced page scan, window = interval
/// = 11.25 ms, i.e. scanning all the time.
fn page_scan() -> Vec<u8> {
    [(0x0000u16, 1u16), (0x0001, 0x0012), (0x0002, 0x0012)]
        .iter()
        .flat_map(|(t, v)| [&t.to_le_bytes()[..], &[2], &v.to_le_bytes()].concat())
        .collect()
}

fn run(keys: &[Key], load: impl Fn() -> Vec<String>) -> io::Result<()> {
    // The chip's firmware may still be loading.
    let start = Instant::now();
    set("waiting for the adapter".into());
    let mut reset = false;
    let (m, index) = loop {
        match adapter() {
            Ok(a) => break a,
            Err(e) if start.elapsed() > Duration::from_secs(30) => return Err(e),
            // A chip that a kernel before left up, with a pad on it, may not set up.
            Err(_) if !reset && start.elapsed() > Duration::from_secs(8) => {
                reset = true;
                fail("the adapter did not come up; resetting it".into());
                // Found before btusb goes: its interfaces say which devices it drove.
                let found = adapters(Path::new("/sys"));
                let _ = std::process::Command::new("rmmod").arg("btusb").status();
                usb_reset(&found);
                load();
            }
            Err(_) => sleep(Duration::from_millis(500)),
        }
    };
    thread::spawn(|| monitor().map_err(|e| note(format!("no trace: {e}"))));
    thread::spawn(|| sdp_server().map_err(|e| note(format!("no SDP server: {e}"))));
    // The listeners keep the default level, as bluetoothd's input server does; a channel counts only on an
    // encrypted link.
    let (ctrl, intr) = (listen(PSM_CTRL)?, listen(PSM_INTR)?);
    let _ = m.cmd(0x000b, index, &[1]); // SSP
    let _ = m.cmd(0x002d, index, &[1]); // Secure Connections
    let mut p = vec![0];
    p.extend((keys.len() as u16).to_le_bytes());
    for k in keys {
        p.extend(k.peer);
        p.extend([0, k.kind]);
        p.extend(k.val);
        p.push(0);
    }
    m.cmd(0x0012, index, &p)?; // Load Link Keys
    // A pad pages its host; BlueZ's default page scan (11.25 ms every 1.28 s)
    // may be what makes it take seconds. A boot loader can scan all the time.
    if let Err(e) = m.cmd(0x004b, index, &page_scan()) {
        note(format!("page scan: {e}"));
    }
    m.cmd(0x0007, index, &[1])?; // Connectable
    m.cmd(0x0005, index, &[1])?; // Powered
    let a = address(&m, index).map_or("?".into(), show);
    let paired: Vec<String> = keys.iter().map(|k| show(k.peer)).collect();
    set(if paired.is_empty() {
        format!("no pairings yet (adapter {a})")
    } else {
        format!("{} paired, switch the pad on (adapter {a})", paired.join(", "))
    });
    let mut waiting: Vec<(OwnedFd, [u8; 6])> = vec![];
    let mut kept = vec![];
    loop {
        let mut fds =
            [&ctrl, &intr, &m.0].map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) };
        if fds[2].revents != 0 {
            event(&m, index);
        }
        if fds[0].revents != 0 {
            match accept(&ctrl) {
                Err(e) => fail(format!("accepting a pad: {e}")),
                Ok((_, peer)) if name(peer).is_none() => fail(format!("not paired: {}", show(peer))),
                Ok((c, peer)) if !encrypted(&c) => fail(format!("{}: the link is not encrypted", show(peer))),
                Ok((c, peer)) => {
                    set(format!("{} connecting", show(peer)));
                    waiting.retain(|(_, p)| *p != peer);
                    waiting.push((c, peer));
                }
            }
        }
        if fds[1].revents != 0 {
            match accept(&intr) {
                Err(e) => fail(format!("accepting a pad: {e}")),
                Ok((i, peer)) => {
                    let Some(at) = waiting.iter().position(|(_, p)| *p == peer) else {
                        continue;
                    };
                    let (c, _) = waiting.remove(at);
                    match add(&c, &i, peer, &name(peer).unwrap_or_default()) {
                        Ok(()) => {
                            connected(peer);
                            // hidp holds the channels; closing them is the kexec's job.
                            kept.push((c, i));
                        }
                        Err(e) => fail(format!("a pad connected, but: {e}")),
                    }
                }
            }
        }
    }
}

/// A paired pad's name.
fn name(peer: [u8; 6]) -> Option<String> {
    PEERS.lock().unwrap().iter().find(|p| p.0 == peer).map(|p| p.1.clone())
}

fn connected(peer: [u8; 6]) {
    FAILED.store(false, Ordering::Relaxed);
    PADS.lock().unwrap().push(peer);
    set(format!("{} connected", show(peer)));
}

/// What the adapter says about a pad, for the menu.
fn event(m: &Mgmt, index: u16) {
    let mut r = [0u8; 512];
    let Ok(n) = recv(&m.0, &mut r) else { return };
    let u = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
    if n < 14 || u(2) != index {
        return;
    }
    let p = &r[6..n];
    let who = |at: usize| show(p[at..at + 6].try_into().unwrap());
    // LE: phones and the like nearby, with addresses that change.
    if p[6] != 0 {
        return;
    }
    match u(0) {
        0x000b => set(format!("{} connected", who(0))),
        0x000c => {
            PADS.lock().unwrap().retain(|a| a[..] != p[..6]);
            fail(format!(
                "{} disconnected ({})",
                who(0),
                match p[7] {
                    1 => "timeout",
                    2 => "by psboot",
                    3 => "by the pad",
                    4 => "authentication failed",
                    _ => "unknown",
                }
            ))
        }
        0x000d => fail(format!("{} could not connect: {:#04x}", who(0), p[7])),
        0x0011 => fail(format!("{} authentication failed: {:#04x}", who(0), p[7])),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    #[test]
    fn adapters() {
        let sys = std::env::temp_dir().join(format!("psboot-bt-{}", std::process::id()));
        let devices = sys.join("bus/usb/devices");
        let add = |name: &str, files: &[(&str, &str)]| {
            fs::create_dir_all(devices.join(name)).unwrap();
            files.iter().for_each(|(f, v)| fs::write(devices.join(name).join(f), format!("{v}\n")).unwrap());
        };
        let hci = [("bInterfaceClass", "e0"), ("bInterfaceSubClass", "01"), ("bInterfaceProtocol", "01")];
        let other = [("bInterfaceClass", "ff"), ("bInterfaceSubClass", "01"), ("bInterfaceProtocol", "01")];
        // An adapter by its class, with two interfaces; one by its driver; a device that is neither.
        add("1-2", &[("busnum", "1"), ("devnum", "3")]);
        add("1-2:1.0", &hci);
        add("1-2:1.1", &hci);
        add("2-1.4", &[("busnum", "2"), ("devnum", "17")]);
        add("2-1.4:1.0", &other);
        std::os::unix::fs::symlink("../../drivers/btusb", devices.join("2-1.4:1.0/driver")).unwrap();
        add("3-1", &[("busnum", "3"), ("devnum", "2")]);
        add("3-1:1.0", &other);
        std::os::unix::fs::symlink("../../drivers/usbhid", devices.join("3-1:1.0/driver")).unwrap();
        add("usb1", &[("busnum", "1"), ("devnum", "1")]);
        let found = super::adapters(&sys);
        fs::remove_dir_all(&sys).unwrap();
        assert_eq!(found.into_iter().collect::<Vec<_>>(), [(1, 3), (2, 17)]);
    }

    #[test]
    fn page_scan() {
        assert_eq!(super::page_scan(), [0, 0, 2, 1, 0, 1, 0, 2, 0x12, 0, 2, 0, 2, 0x12, 0]);
    }
}
