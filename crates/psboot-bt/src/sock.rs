//! Bluetooth sockets: HCI channels, the management interface, L2CAP.
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub const BTPROTO_L2CAP: libc::c_int = 0;
const BTPROTO_HCI: libc::c_int = 1;
pub const HCI_CHANNEL_MONITOR: u16 = 2;
const HCI_CHANNEL_CONTROL: u16 = 3;
const BT_SECURITY: libc::c_int = 4;

pub fn sock(kind: libc::c_int, proto: libc::c_int) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(libc::AF_BLUETOOTH, kind | libc::SOCK_CLOEXEC, proto) };
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
}

pub fn check(r: libc::c_int) -> io::Result<()> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

pub fn timeout(fd: &OwnedFd, secs: i64) {
    let tv = libc::timeval { tv_sec: secs, tv_usec: 0 };
    let p = (&tv as *const libc::timeval).cast();
    unsafe {
        libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, p, size_of::<libc::timeval>() as _)
    };
}

pub fn recv(fd: &OwnedFd, b: &mut [u8]) -> io::Result<usize> {
    let n = unsafe { libc::recv(fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

pub fn send(fd: &OwnedFd, b: &[u8]) -> io::Result<()> {
    check(unsafe { libc::send(fd.as_raw_fd(), b.as_ptr().cast(), b.len(), 0) } as _)
}

pub fn hci(channel: u16) -> io::Result<OwnedFd> {
    let fd = sock(libc::SOCK_RAW, BTPROTO_HCI)?;
    #[repr(C)]
    struct Sa {
        family: u16,
        dev: u16,
        channel: u16,
    }
    let sa = Sa { family: libc::AF_BLUETOOTH as u16, dev: 0xffff, channel };
    check(unsafe { libc::bind(fd.as_raw_fd(), (&sa as *const Sa).cast(), size_of::<Sa>() as _) })?;
    Ok(fd)
}

/// The management interface (mgmt-api.txt).
pub struct Mgmt(pub OwnedFd);

impl Mgmt {
    pub fn open() -> io::Result<Mgmt> {
        let fd = hci(HCI_CHANNEL_CONTROL)?;
        timeout(&fd, 5);
        Ok(Mgmt(fd))
    }

    pub fn cmd(&self, op: u16, index: u16, params: &[u8]) -> io::Result<Vec<u8>> {
        match self.call(op, index, params, &mut |_, _| {})? {
            (0, r) => Ok(r),
            (s, _) => Err(io::Error::other(format!("mgmt command {op:#06x}: status {s:#04x}"))),
        }
    }

    /// The command's status and answer; `event` sees the events that come before.
    pub fn call(
        &self,
        op: u16,
        index: u16,
        params: &[u8],
        event: &mut dyn FnMut(u16, &[u8]),
    ) -> io::Result<(u8, Vec<u8>)> {
        let mut b = [op.to_le_bytes(), index.to_le_bytes(), (params.len() as u16).to_le_bytes()].concat();
        b.extend_from_slice(params);
        send(&self.0, &b)?;
        let mut r = [0u8; 1024];
        loop {
            let n = recv(&self.0, &mut r)?;
            let u = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
            if n < 6 || u(2) != index {
                continue;
            }
            // Command Complete or Command Status for this command.
            if n >= 9 && matches!(u(0), 1 | 2) && u(6) == op {
                return Ok((r[8], r[9..n].to_vec()));
            }
            event(u(0), &r[6..n]);
        }
    }
}

pub fn l2cap_addr(psm: u16, peer: [u8; 6]) -> [u8; 14] {
    let mut a = [0u8; 14];
    a[..2].copy_from_slice(&(libc::AF_BLUETOOTH as u16).to_ne_bytes());
    a[2..4].copy_from_slice(&psm.to_le_bytes());
    a[4..10].copy_from_slice(&peer);
    a
}

pub fn listen(psm: u16) -> io::Result<OwnedFd> {
    let fd = sock(libc::SOCK_SEQPACKET, BTPROTO_L2CAP)?;
    let a = l2cap_addr(psm, [0; 6]);
    check(unsafe { libc::bind(fd.as_raw_fd(), a.as_ptr().cast(), a.len() as _) })?;
    check(unsafe { libc::listen(fd.as_raw_fd(), 4) })?;
    Ok(fd)
}

/// Whether a connected channel's link is encrypted, which takes the peer's link key: its address alone can be
/// anyone's. The kernel gives the link's key size, 0 until encryption is on.
pub fn encrypted(fd: &OwnedFd) -> bool {
    let mut sec = [0u8; 2]; // struct bt_security: level, key_size
    let mut len = sec.len() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(fd.as_raw_fd(), libc::SOL_BLUETOOTH, BT_SECURITY, sec.as_mut_ptr().cast(), &mut len)
    };
    r == 0 && sec[1] > 0
}

/// An L2CAP channel to `peer`.
pub fn connect(psm: u16, peer: [u8; 6]) -> io::Result<OwnedFd> {
    let fd = sock(libc::SOCK_SEQPACKET, BTPROTO_L2CAP)?;
    timeout(&fd, 5);
    let a = l2cap_addr(psm, peer);
    check(unsafe { libc::connect(fd.as_raw_fd(), a.as_ptr().cast(), a.len() as _) })?;
    Ok(fd)
}

pub fn accept(fd: &OwnedFd) -> io::Result<(OwnedFd, [u8; 6])> {
    let mut a = [0u8; 14];
    let mut len = a.len() as libc::socklen_t;
    let c = unsafe { libc::accept4(fd.as_raw_fd(), a.as_mut_ptr().cast(), &mut len, libc::SOCK_CLOEXEC) };
    check(c)?;
    Ok((unsafe { OwnedFd::from_raw_fd(c) }, a[4..10].try_into().unwrap()))
}
