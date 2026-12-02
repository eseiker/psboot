//! A Bluetooth DualSense for the menu, without bluetoothd: the link keys go
//! to the kernel over the management socket, the adapter takes
//! connections, and the pad's two HID channels go to hidp, where
//! hid-playstation picks it up. The pad connects on its own when its PS
//! button is pressed, as to any host that has its keys. A pad in pairing
//! mode pairs from the menu; its keys then go to the OS that boots.
mod hid;
mod keys;
mod kmsg;
mod sdp;
mod sock;
mod trace;

pub use keys::{Key, Paired, keys_bluez, save_bluez};
pub use kmsg::Kmsg;
pub use trace::trace;

use hid::add;
use sdp::{sdp_raw, sdp_server, split};
use sock::{Mgmt, accept, connect, listen, recv, timeout};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use trace::{monitor, note};

const PSM_CTRL: u16 = 0x11;
const PSM_INTR: u16 = 0x13;

static STATUS: Mutex<String> = Mutex::new(String::new());
/// Pads that may connect: paired with an OS, or here.
static PEERS: Mutex<Vec<[u8; 6]>> = Mutex::new(vec![]);
/// Pads connected now.
static PADS: Mutex<Vec<[u8; 6]>> = Mutex::new(vec![]);
/// Channels hidp holds, of pads connected from here.
static KEPT: Mutex<Vec<OwnedFd>> = Mutex::new(vec![]);
static ADAPTER: Mutex<Option<[u8; 6]>> = Mutex::new(None);
static NEW: Mutex<Vec<Paired>> = Mutex::new(vec![]);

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

/// Lets paired pads connect, in the background, until stage-1 kexecs.
/// `load` loads the adapter's driver; it returns the modules that failed.
pub fn start<F: Fn() -> Vec<String> + Send + Copy + 'static>(keys: Vec<Key>, load: F) {
    set("loading the driver".into());
    thread::spawn(move || {
        let failed = load();
        if !failed.is_empty() {
            fail(format!("could not load {}", failed.join(", ")));
        }
        if let Err(e) = run(&keys, load) {
            fail(format!("{e}"));
        }
    });
}

/// Whether the adapter is up.
pub fn ready() -> bool {
    ADAPTER.lock().is_ok_and(|a| a.is_some())
}

/// How many pads are connected.
pub fn pads() -> usize {
    PADS.lock().map_or(0, |p| p.len())
}

/// Pairings made here.
pub fn paired() -> Vec<Paired> {
    NEW.lock().map(|n| n.clone()).unwrap_or_default()
}

/// An address as printed: AA:BB:...
pub fn show(a: [u8; 6]) -> String {
    a.iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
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

/// USB IDs of the PS5s' Bluetooth chips.
const CHIPS: [&str; 3] = ["0e8d:3603", "0e8d:3605", "1286:2059"];
const USBDEVFS_RESET: libc::Ioctl = 0x5514;

/// A USB port reset of the Bluetooth chip.
fn usb_reset() {
    for d in fs::read_dir("/sys/bus/usb/devices").into_iter().flatten().flatten() {
        let r = |f: &str| fs::read_to_string(d.path().join(f)).unwrap_or_default();
        let id = format!("{}:{}", r("idVendor").trim(), r("idProduct").trim());
        if !CHIPS.contains(&id.as_str()) {
            continue;
        }
        let (Ok(bus), Ok(dev)) = (r("busnum").trim().parse::<u32>(), r("devnum").trim().parse::<u32>()) else {
            continue;
        };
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
                let _ = std::process::Command::new("rmmod").arg("btusb").status();
                usb_reset();
                load();
            }
            Err(_) => sleep(Duration::from_millis(500)),
        }
    };
    thread::spawn(|| monitor().map_err(|e| note(format!("no trace: {e}"))));
    thread::spawn(|| sdp_server().map_err(|e| note(format!("no SDP server: {e}"))));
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
    *PEERS.lock().unwrap() = keys.iter().map(|k| k.peer).collect();
    // A pad pages its host; BlueZ's default page scan (11.25 ms every 1.28 s)
    // may be what makes it take seconds. A boot loader can scan all the time.
    if let Err(e) = m.cmd(0x004b, index, &page_scan()) {
        note(format!("page scan: {e}"));
    }
    m.cmd(0x0007, index, &[1])?; // Connectable
    m.cmd(0x0005, index, &[1])?; // Powered
    let a = address(&m, index);
    *ADAPTER.lock().unwrap() = a.or(Some([0; 6]));
    let a = a.map_or("?".into(), show);
    let paired: Vec<String> = keys.iter().map(|k| show(k.peer)).collect();
    set(match paired.is_empty() {
        true => format!("no pairings yet (adapter {a})"),
        false => format!("{} paired, press the PS button (adapter {a})", paired.join(", ")),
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
                Ok((_, peer)) if !PEERS.lock().unwrap().contains(&peer) => fail(format!("not paired: {}", show(peer))),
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
                    match add(&c, &i, peer) {
                        Ok(()) => connected(peer),
                        Err(e) => fail(format!("a pad connected, but: {e}")),
                    }
                    // hidp holds the channels; closing them is the kexec's job.
                    kept.push((c, i));
                }
            }
        }
    }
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
                    2 => "by stage-1",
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

/// A device nearby, found by inquiry.
pub struct Found {
    pub addr: [u8; 6],
    pub name: String,
    pub class: u32,
}

/// A Device Found event: BR/EDR peripherals (pads, keyboards, mice) only.
fn found(p: &[u8]) -> Option<Found> {
    let eir = p.get(14..14 + u16::from_le_bytes([*p.get(12)?, *p.get(13)?]) as usize)?;
    let (mut name, mut class) = (String::new(), 0);
    let mut e = eir;
    while let [len, rest @ ..] = e
        && *len > 0
        && rest.len() >= *len as usize
    {
        let (t, d) = (rest[0], &rest[1..*len as usize]);
        match t {
            0x08 | 0x09 if name.is_empty() || t == 0x09 => name = String::from_utf8_lossy(d).into(),
            0x0d if d.len() == 3 => class = u32::from_le_bytes([d[0], d[1], d[2], 0]),
            _ => {}
        }
        e = &rest[*len as usize..];
    }
    (p[6] == 0 && class >> 8 & 0x1f == 5).then(|| Found { addr: p[..6].try_into().unwrap(), name, class })
}

/// Looks for devices in pairing mode for `secs` seconds.
pub fn discover(secs: u64) -> io::Result<Vec<Found>> {
    let (m, index) = adapter()?;
    m.cmd(0x0023, index, &[1])?; // Start Discovery: BR/EDR
    timeout(&m.0, 1);
    let (end, mut all) = (Instant::now() + Duration::from_secs(secs), Vec::<Found>::new());
    let mut r = [0u8; 1024];
    while Instant::now() < end {
        let Ok(n) = recv(&m.0, &mut r) else { continue };
        let (op, p) = (u16::from_le_bytes([r[0], r[1]]), &r[6..n.max(6)]);
        match op {
            0x0012 => {
                let Some(f) = found(p) else { continue };
                match all.iter_mut().find(|x| x.addr == f.addr) {
                    Some(x) if !f.name.is_empty() => x.name = f.name,
                    Some(_) => {}
                    None => all.push(f),
                }
            }
            // The inquiry is over.
            0x0013 if p.get(1) == Some(&0) => break,
            _ => {}
        }
    }
    let _ = m.cmd(0x0024, index, &[1]); // Stop Discovery
    Ok(all)
}

/// Pairs with a device in pairing mode and connects it as a pad.
pub fn pair(f: &Found) -> io::Result<()> {
    let (m, index) = adapter()?;
    let peer = f.addr;
    PEERS.lock().unwrap().push(peer);
    let mut addr = peer.to_vec();
    addr.push(0); // BR/EDR
    // A key it no longer has.
    let _ = m.cmd(0x001b, index, &[&addr[..], &[0]].concat()); // Unpair Device
    m.cmd(0x0009, index, &[1])?; // Bondable
    timeout(&m.0, 40);
    let mut key = None;
    let (status, _) = m.call(0x0019, index, &[&addr[..], &[3]].concat(), &mut |op, p| {
        // New Link Key, for this pad.
        if op == 0x0009 && p.len() >= 25 && p[1..7] == peer {
            key = Some(Key { peer, kind: p[8], val: p[9..25].try_into().unwrap() });
        }
    })?; // Pair Device, as NoInputNoOutput
    timeout(&m.0, 5);
    let key = match (status, key) {
        (0, Some(k)) => k,
        (0, None) => return Err(io::Error::other("paired, but no key came")),
        (4 | 8, _) => return Err(io::Error::other("it did not answer: is it still in pairing mode?")),
        (5, _) => return Err(io::Error::other("authentication failed")),
        (s, _) => return Err(io::Error::other(format!("pairing failed: status {s:#04x}"))),
    };
    let records = [0x1124, 0x1200]
        .iter()
        .filter_map(|&u| sdp_raw(peer, u).ok())
        .flat_map(|a| split(&a).into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>())
        .collect();
    let adapter = ADAPTER.lock().unwrap().unwrap_or_default();
    NEW.lock().unwrap().push(Paired { adapter, key, name: f.name.clone(), class: f.class, records });
    // It may open its HID channels itself; else they are opened from here, as bluetoothd does.
    for _ in 0..10 {
        if PADS.lock().unwrap().contains(&peer) {
            return Ok(());
        }
        sleep(Duration::from_millis(200));
    }
    let (c, i) = (connect(PSM_CTRL, peer)?, connect(PSM_INTR, peer)?);
    match add(&c, &i, peer) {
        Ok(()) => connected(peer),
        Err(_) if PADS.lock().unwrap().contains(&peer) => {}
        Err(e) => return Err(e),
    }
    KEPT.lock().unwrap().extend([c, i]);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn found() {
        // A DualSense: class 0x002508, its name.
        let mut p = vec![3, 2, 1, 0x5e, 0x5a, 0xa0, 0, 0xc0, 0, 0, 0, 0];
        let eir = [&[4, 0x0d, 0x08, 0x25, 0][..], &[20, 0x09], b"Wireless Controller"].concat();
        p.extend((eir.len() as u16).to_le_bytes());
        p.extend(&eir);
        let f = super::found(&p).unwrap();
        assert_eq!((f.addr[5], f.name.as_str(), f.class), (0xa0, "Wireless Controller", 0x2508));
        // A phone.
        p[17] = 0x02;
        assert!(super::found(&p).is_none());
    }

    #[test]
    fn page_scan() {
        assert_eq!(super::page_scan(), [0, 0, 2, 1, 0, 1, 0, 2, 0x12, 0, 2, 0, 2, 0x12, 0]);
    }
}
