//! The pad's HID channels to hidp.
use super::sdp::{De, attr, sdp, uint};
use super::sock::{check, sock};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

const BTPROTO_HIDP: libc::c_int = 6;
const HIDPCONNADD: libc::Ioctl = 0x4004_48c8;

#[repr(C)]
struct ConnAdd {
    ctrl: libc::c_int,
    intr: libc::c_int,
    parser: u16,
    rd_size: u16,
    rd: *const u8,
    country: u8,
    subclass: u8,
    vendor: u16,
    product: u16,
    version: u16,
    flags: u32,
    idle_to: u32,
    name: [u8; 128],
}

/// The pad's HID channels to the kernel, as bluetoothd does with UserspaceHID=false.
pub fn add(ctrl: &OwnedFd, intr: &OwnedFd, peer: [u8; 6], called: &str) -> io::Result<()> {
    let hid = sdp(peer, 0x1124)?;
    let pnp = sdp(peer, 0x1200).unwrap_or(De::Other);
    let rd = match attr(&hid, 0x0206) {
        Some(De::List(l)) => l.iter().find_map(|d| match d {
            De::List(p) if p.first() == Some(&De::Uint(0x22)) => match p.get(1) {
                Some(De::Data(rd)) => Some(rd.clone()),
                _ => None,
            },
            _ => None,
        }),
        _ => None,
    }
    .ok_or_else(|| io::Error::other("no HID report descriptor"))?;
    let rd_size = u16::try_from(rd.len()).map_err(|_| io::Error::other("the HID report descriptor is too long"))?;
    let called = if called.is_empty() { "Bluetooth pad" } else { called }.as_bytes();
    let mut name = [0u8; 128];
    let n = called.len().min(name.len() - 1);
    name[..n].copy_from_slice(&called[..n]);
    let req = ConnAdd {
        ctrl: ctrl.as_raw_fd(),
        intr: intr.as_raw_fd(),
        parser: uint(attr(&hid, 0x0201)) as u16,
        rd_size,
        rd: rd.as_ptr(),
        country: uint(attr(&hid, 0x0203)) as u8,
        subclass: uint(attr(&hid, 0x0202)) as u8,
        vendor: uint(attr(&pnp, 0x0201)) as u16,
        product: uint(attr(&pnp, 0x0202)) as u16,
        version: uint(attr(&pnp, 0x0203)) as u16,
        flags: (uint(attr(&hid, 0x0204)) != 0) as u32 | ((uint(attr(&hid, 0x020e)) != 0) as u32) << 1,
        idle_to: 0,
        name,
    };
    let s = sock(libc::SOCK_RAW, BTPROTO_HIDP)?;
    check(unsafe { libc::ioctl(s.as_raw_fd(), HIDPCONNADD, &req) })
}
