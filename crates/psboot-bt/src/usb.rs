//! The adapter over usbfs, before its driver has it: the links that whatever ran before left on the chip.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const USBDEVFS_CONTROL: libc::Ioctl = 0xc018_5500u32 as libc::Ioctl;
const USBDEVFS_BULK: libc::Ioctl = 0xc018_5502u32 as libc::Ioctl;
const USBDEVFS_CLAIMINTERFACE: libc::Ioctl = 0x8004_550fu32 as libc::Ioctl;
const USBDEVFS_RELEASEINTERFACE: libc::Ioctl = 0x8004_5510u32 as libc::Ioctl;

#[repr(C)]
struct Ctrl {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut libc::c_void,
}

#[repr(C)]
struct Bulk {
    ep: u32,
    len: u32,
    timeout: u32,
    data: *mut libc::c_void,
}

/// An HCI interface of a USB adapter: its device node, interface number and event (interrupt IN) endpoint.
#[derive(Debug, PartialEq)]
pub struct Hci {
    pub node: PathBuf,
    pub iface: u8,
    pub events: u8,
}

/// An HCI interface under `sys` (/sys): class e0/01/01, alternate setting 0, with an interrupt IN endpoint.
#[derive(Debug, PartialEq)]
pub struct Seen {
    /// Its name in sysfs: <bus>-<port>:<config>.<interface>.
    pub name: String,
    /// The driver that holds it.
    pub driver: Option<String>,
    pub hci: Hci,
}

/// The HCI interfaces under `sys` (/sys).
pub fn interfaces(sys: &Path) -> Vec<Seen> {
    let devices = sys.join("bus/usb/devices");
    let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let mut found = vec![];
    for i in fs::read_dir(&devices).into_iter().flatten().flatten() {
        let name = i.file_name().to_string_lossy().into_owned();
        let Some((dev, _)) = name.split_once(':') else { continue };
        let class = ["bInterfaceClass", "bInterfaceSubClass", "bInterfaceProtocol"].map(|f| read(i.path().join(f)));
        if class != ["e0", "01", "01"] || read(i.path().join("bAlternateSetting")) != "0" {
            continue;
        }
        let events = fs::read_dir(i.path()).into_iter().flatten().flatten().find_map(|e| {
            let ep = e.path();
            let addr = u8::from_str_radix(&read(ep.join("bEndpointAddress")), 16).ok()?;
            (read(ep.join("type")) == "Interrupt" && addr & 0x80 != 0).then_some(addr)
        });
        let driver = fs::read_link(i.path().join("driver"))
            .ok()
            .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()));
        let number = |f: &str| read(devices.join(dev).join(f)).parse::<u32>();
        if let (Some(events), Ok(iface), Ok(bus), Ok(d)) = (
            events,
            u8::from_str_radix(&read(i.path().join("bInterfaceNumber")), 16),
            number("busnum"),
            number("devnum"),
        ) {
            let node = PathBuf::from(format!("/dev/bus/usb/{bus:03}/{d:03}"));
            found.push(Seen { name, driver, hci: Hci { node, iface, events } });
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// The USB devices under `sys` (/sys), as vendor:product.
pub fn ids(sys: &Path) -> String {
    let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let mut ids: Vec<String> = fs::read_dir(sys.join("bus/usb/devices"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|d| !d.file_name().to_string_lossy().contains(':'))
        .map(|d| format!("{}:{}", read(d.path().join("idVendor")), read(d.path().join("idProduct"))))
        .collect();
    ids.sort();
    ids.join(" ")
}

struct Claimed<'a>(&'a File, u32);

impl Drop for Claimed<'_> {
    fn drop(&mut self) {
        unsafe { libc::ioctl(self.0.as_raw_fd(), USBDEVFS_RELEASEINTERFACE, &self.1) };
    }
}

fn command(f: &File, iface: u8, op: u16, params: &[u8]) -> bool {
    let mut pkt = [&op.to_le_bytes()[..], &[params.len() as u8], params].concat();
    let c = Ctrl {
        request_type: 0x20, // class, to the device
        request: 0,
        value: 0,
        index: iface as u16,
        length: pkt.len() as u16,
        timeout: 500,
        data: pkt.as_mut_ptr().cast(),
    };
    unsafe { libc::ioctl(f.as_raw_fd(), USBDEVFS_CONTROL, &c) >= 0 }
}

/// The next event packet, waiting up to `ms`.
fn event(f: &File, ep: u8, ms: u32) -> Option<Vec<u8>> {
    let mut b = vec![0u8; 64];
    let r = Bulk { ep: ep as u32, len: b.len() as u32, timeout: ms, data: b.as_mut_ptr().cast() };
    let n = unsafe { libc::ioctl(f.as_raw_fd(), USBDEVFS_BULK, &r) };
    (n >= 0).then(|| {
        b.truncate(n as usize);
        b
    })
}

/// The Command Status of HCI Disconnect in `p`, if that is what it is.
fn disconnect_status(p: &[u8]) -> Option<u8> {
    match p {
        [0x0f, 4, status, _, 0x06, 0x04, ..] => Some(*status),
        _ => None,
    }
}

/// Ends, with HCI Disconnect, the links that something before left on `hci`'s chip: a PS5 woken by a pad's PS
/// button boots Linux with that pad's link up, and the driver's reset ends it without telling the pad, which then
/// ignores its PS button until the link times out. The pad hears "remote user terminated" now. Which handles are
/// in use is not known: each is tried, and the chip's Command Status says. Returns the handles that were up, or
/// why nothing could be asked.
pub fn drop_links(hci: &Hci) -> Result<Vec<u16>, String> {
    let err = |what: &str| format!("{what}: {}", io::Error::last_os_error());
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&hci.node)
        .map_err(|e| format!("{}: {e}", hci.node.display()))?;
    let iface = hci.iface as u32;
    if unsafe { libc::ioctl(f.as_raw_fd(), USBDEVFS_CLAIMINTERFACE, &iface) } < 0 {
        return Err(err("claim"));
    }
    let _claimed = Claimed(&f, iface);
    // What the chip had queued for whatever ran before.
    let mut queued = 0;
    while queued < 64 && event(&f, hci.events, 20).is_some() {
        queued += 1;
    }
    // Read Local Version Information: whether the chip runs HCI at all.
    if !command(&f, hci.iface, 0x1001, &[]) {
        return Err(err("command"));
    }
    let mut seen = vec![];
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end
        && !seen.iter().any(|p: &Vec<u8>| p.starts_with(&[0x0e]) && p.get(3..5) == Some(&[1, 0x10]))
    {
        match event(&f, hci.events, 200) {
            Some(p) => seen.push(p),
            None if seen.is_empty() => {}
            None => break,
        }
    }
    if !seen.iter().any(|p| p.starts_with(&[0x0e])) {
        let hex = |p: &Vec<u8>| p.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>();
        let what = seen.iter().map(hex).collect::<Vec<_>>().join(" ");
        return Err(format!(
            "no HCI answer ({queued} queued events{}{what})",
            if what.is_empty() { "" } else { "; then " }
        ));
    }
    let mut up = vec![];
    for handle in 0..=0x0effu16 {
        let [lo, hi] = handle.to_le_bytes();
        if !command(&f, hci.iface, 0x0406, &[lo, hi, 0x13]) {
            return Err(err(&format!("Disconnect {handle:#05x}")));
        }
        let end = Instant::now() + Duration::from_millis(300);
        let status = loop {
            let left = end.saturating_duration_since(Instant::now()).as_millis() as u32;
            match event(&f, hci.events, left.max(1)) {
                Some(p) if disconnect_status(&p).is_some() => break disconnect_status(&p),
                Some(_) if left > 0 => continue,
                _ => break None,
            }
        };
        match status {
            Some(0) => up.push(handle),
            Some(_) => {}
            None => return Err(format!("no answer to Disconnect {handle:#05x}, after {up:x?}")),
        }
    }
    Ok(up)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interfaces() {
        let sys = std::env::temp_dir().join(format!("psboot-bt-usb-{}", std::process::id()));
        let devices = sys.join("bus/usb/devices");
        let add = |name: &str, files: &[(&str, &str)]| {
            fs::create_dir_all(devices.join(name)).unwrap();
            files.iter().for_each(|(f, v)| fs::write(devices.join(name).join(f), format!("{v}\n")).unwrap());
        };
        let hci = |n: &'static str| {
            [
                ("bInterfaceClass", "e0"),
                ("bInterfaceSubClass", "01"),
                ("bInterfaceProtocol", "01"),
                ("bAlternateSetting", " 0"),
                ("bInterfaceNumber", n),
            ]
        };
        add("1-4", &[("busnum", "1"), ("devnum", "5")]);
        add("1-4:1.0", &hci("00"));
        add("1-4:1.0/ep_81", &[("bEndpointAddress", "81"), ("type", "Interrupt")]);
        add("1-4:1.0/ep_02", &[("bEndpointAddress", "02"), ("type", "Bulk")]);
        // Isochronous, for audio: no interrupt endpoint.
        add("1-4:1.1", &hci("01"));
        add("1-4:1.1/ep_83", &[("bEndpointAddress", "83"), ("type", "Isoc")]);
        // Held by a driver: listed with it.
        add("2-1", &[("busnum", "2"), ("devnum", "2")]);
        add("2-1:1.0", &hci("00"));
        add("2-1:1.0/ep_81", &[("bEndpointAddress", "81"), ("type", "Interrupt")]);
        std::os::unix::fs::symlink("../../drivers/btusb", devices.join("2-1:1.0/driver")).unwrap();
        let found = super::interfaces(&sys);
        fs::remove_dir_all(&sys).unwrap();
        let hci = |node: &str| Hci { node: node.into(), iface: 0, events: 0x81 };
        assert_eq!(
            found,
            [
                Seen { name: "1-4:1.0".into(), driver: None, hci: hci("/dev/bus/usb/001/005") },
                Seen { name: "2-1:1.0".into(), driver: Some("btusb".into()), hci: hci("/dev/bus/usb/002/002") },
            ]
        );
    }

    #[test]
    fn status() {
        assert_eq!(disconnect_status(&[0x0f, 4, 0x02, 1, 0x06, 0x04]), Some(2));
        assert_eq!(disconnect_status(&[0x0f, 4, 0x00, 1, 0x06, 0x04]), Some(0));
        assert_eq!(disconnect_status(&[0x0f, 4, 0x00, 1, 0x05, 0x04]), None);
        assert_eq!(disconnect_status(&[0x05, 4, 0, 1, 0, 0x13]), None);
    }
}
