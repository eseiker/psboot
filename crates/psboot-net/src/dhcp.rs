//! DHCPv4 over a packet socket: before it has an address an interface
//! takes no unicast reply, and some servers (QEMU's) send one anyway.
use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

/// What the server offers that psboot uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Lease {
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub server: Option<Ipv4Addr>,
    /// Option 67, or the BOOTP file field.
    pub bootfile: Option<String>,
    /// Where the boot file is (PXE's TFTP server): option 66, or the BOOTP next-server field.
    pub next: Option<String>,
}

const COOKIE: [u8; 4] = [99, 130, 83, 99];
/// RFC 4578 client architecture: psboot starts as an EFI application, so x86-64 UEFI (7) or ARM64 UEFI (11).
const ARCH: u8 = if cfg!(target_arch = "aarch64") { 11 } else { 7 };

/// A BOOTP request: `kind` 1 discover, 3 request (of `want` from `server`).
fn request(xid: u32, mac: [u8; 6], kind: u8, want: Option<(Ipv4Addr, Ipv4Addr)>) -> Vec<u8> {
    let mut b = vec![0u8; 236];
    b[..4].copy_from_slice(&[1, 1, 6, 0]);
    b[4..8].copy_from_slice(&xid.to_be_bytes());
    b[10] = 0x80; // replies by broadcast
    b[28..34].copy_from_slice(&mac);
    b.extend(COOKIE);
    b.extend([53, 1, kind]);
    if let Some((ip, server)) = want {
        b.extend([50, 4]);
        b.extend(ip.octets());
        b.extend([54, 4]);
        b.extend(server.octets());
    }
    // Asks for mask, router, DNS, boot server and file name. Says it is a PXE client of psboot's architecture,
    // its user class psboot (RFC 3004: each class after its length), so that a server may give it a list of
    // entries instead.
    b.extend([55, 5, 1, 3, 6, 66, 67, 93, 2, 0, ARCH, 60, 32]);
    b.extend(format!("PXEClient:Arch:{ARCH:05}:UNDI:003016").as_bytes());
    b.extend([77, 7, 6]);
    b.extend(b"psboot");
    b.push(255);
    b
}

/// A reply to `xid` for `mac`: its message type and lease.
fn reply(b: &[u8], xid: u32, mac: [u8; 6]) -> Option<(u8, Lease)> {
    if b.len() < 240 || b[0] != 2 || b[4..8] != xid.to_be_bytes() || b[28..34] != mac || b[236..240] != COOKIE {
        return None;
    }
    let ip4 = |v: &[u8]| v.get(..4).map(|o| Ipv4Addr::new(o[0], o[1], o[2], o[3]));
    let mut l = Lease {
        ip: ip4(&b[16..20])?,
        // Without option 1: a /24, the usual LAN's.
        mask: Ipv4Addr::new(255, 255, 255, 0),
        router: None,
        dns: vec![],
        server: None,
        bootfile: None,
        next: ip4(&b[20..24]).filter(|n| !n.is_unspecified()).map(|n| n.to_string()),
    };
    let file = String::from_utf8_lossy(b[108..236].split(|&c| c == 0).next().unwrap_or_default()).into_owned();
    l.bootfile = Some(file).filter(|f| !f.is_empty());
    let mut kind = 0;
    let mut o = &b[240..];
    while let [code, rest @ ..] = o {
        match code {
            0 => o = rest,
            255 => break,
            _ => {
                let (&len, rest) = rest.split_first()?;
                let v = rest.get(..len as usize)?;
                match code {
                    1 => l.mask = ip4(v)?,
                    3 => l.router = ip4(v),
                    6 => l.dns = v.chunks_exact(4).filter_map(ip4).collect(),
                    53 => kind = *v.first()?,
                    54 => l.server = ip4(v),
                    66 => l.next = Some(String::from_utf8_lossy(v).trim_end_matches('\0').to_string()),
                    67 => l.bootfile = Some(String::from_utf8_lossy(v).trim_end_matches('\0').to_string()),
                    _ => {}
                }
                o = &rest[len as usize..];
            }
        }
    }
    Some((kind, l))
}

fn sum(b: &[u8]) -> u16 {
    let mut s: u32 = b.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32).sum();
    while s > 0xffff {
        s = (s & 0xffff) + (s >> 16);
    }
    !(s as u16)
}

/// `bootp` in UDP from port 68 to 67, in IP from 0.0.0.0 to 255.255.255.255.
fn packet(bootp: &[u8]) -> Vec<u8> {
    let len = 28 + bootp.len();
    let mut p = vec![0x45, 0, (len >> 8) as u8, len as u8, 0, 0, 0, 0, 64, 17, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255];
    let c = sum(&p);
    p[10..12].copy_from_slice(&c.to_be_bytes());
    p.extend([0, 68, 0, 67, ((len - 20) >> 8) as u8, (len - 20) as u8, 0, 0]);
    p.extend(bootp);
    p
}

/// The BOOTP payload of an IP packet to UDP port 68.
fn payload(p: &[u8]) -> Option<&[u8]> {
    let ihl = (*p.first()? & 0xf) as usize * 4;
    if p.get(9) != Some(&17) || p.get(ihl + 2..ihl + 4) != Some(&[0, 68]) {
        return None;
    }
    p.get(ihl + 8..)
}

/// A packet socket on interface `index`, for IP.
struct Sock {
    fd: i32,
    index: i32,
}

impl Sock {
    fn open(index: i32) -> io::Result<Sock> {
        let proto = (libc::ETH_P_IP as u16).to_be();
        let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, proto as i32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let s = Sock { fd, index };
        let a = s.addr();
        let r = unsafe { libc::bind(fd, (&raw const a).cast(), size_of::<libc::sockaddr_ll>() as u32) };
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(s) }
    }

    fn addr(&self) -> libc::sockaddr_ll {
        let mut a: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        a.sll_family = libc::AF_PACKET as u16;
        a.sll_protocol = (libc::ETH_P_IP as u16).to_be();
        a.sll_ifindex = self.index;
        a.sll_halen = 6;
        a.sll_addr[..6].fill(0xff);
        a
    }

    fn send(&self, b: &[u8]) -> io::Result<()> {
        let a = self.addr();
        let len = size_of::<libc::sockaddr_ll>() as u32;
        let n = unsafe { libc::sendto(self.fd, b.as_ptr().cast(), b.len(), 0, (&raw const a).cast(), len) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// One packet, or None after `wait`.
    fn recv(&self, wait: Duration) -> Option<Vec<u8>> {
        let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut pfd, 1, wait.as_millis() as i32) } <= 0 {
            return None;
        }
        let mut b = vec![0u8; 2048];
        let n = unsafe { libc::recv(self.fd, b.as_mut_ptr().cast(), b.len(), 0) };
        (n > 0).then(|| {
            b.truncate(n as usize);
            b
        })
    }
}

impl Drop for Sock {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

/// Discover, offer, request, ack on the interface, within `wait`.
pub fn lease(index: i32, mac: [u8; 6], wait: Duration) -> io::Result<Lease> {
    let s = Sock::open(index)?;
    // Not to be guessed by another host on the link.
    let xid = u32::from_ne_bytes(crate::random()?);
    let end = Instant::now() + wait;
    let mut want: Option<Lease> = None;
    let usable = |l: &Lease| !(l.ip.is_unspecified() || l.ip.is_broadcast() || l.ip.is_multicast());
    while Instant::now() < end {
        let kind = if want.is_some() { 3 } else { 1 };
        let ask = want.as_ref().map(|l| (l.ip, l.server.unwrap_or(Ipv4Addr::UNSPECIFIED)));
        s.send(&packet(&request(xid, mac, kind, ask)))?;
        let resend = Instant::now() + Duration::from_secs(2);
        // Other packets, however many, do not put off the resend or the end.
        while Instant::now() < resend
            && let Some(p) = s.recv(resend.saturating_duration_since(Instant::now()))
        {
            match (payload(&p).and_then(|b| reply(b, xid, mac)), &want) {
                (Some((2, l)), None) if usable(&l) => {
                    want = Some(l);
                    break;
                }
                (Some((5, l)), Some(w)) if l.server == w.server && usable(&l) => return Ok(l),
                (Some((6, l)), Some(w)) if l.server == w.server => want = None,
                _ => {}
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "no DHCP lease"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mac = [0x52, 0x54, 0, 0x12, 0x34, 0x56];
        let r = request(7, mac, 1, None);
        assert!(r[240..].windows(4).any(|o| o == [93, 2, 0, ARCH]), "client architecture");
        assert!(r[240..].windows(9).any(|o| o == b"\x4d\x07\x06psboot"), "user class, RFC 3004");
        let p = packet(&r);
        assert_eq!(sum(&p[..20]), 0);
        assert_eq!(payload(&p), None, "to port 67");
        // A server's ack, as QEMU's slirp makes it.
        let mut a = r.clone();
        a[0] = 2;
        a[16..20].copy_from_slice(&[10, 0, 2, 15]);
        a[20..24].copy_from_slice(&[10, 0, 2, 2]);
        a[108..120].copy_from_slice(b"pxe/boot.efi");
        a.truncate(240);
        a.extend([53, 1, 5, 1, 4, 255, 255, 255, 0, 3, 4, 10, 0, 2, 2, 6, 8, 10, 0, 2, 3, 1, 1, 1, 1, 0, 255]);
        let mut ip =
            vec![0x45, 0, 0, 0, 0, 0, 0, 0, 64, 17, 0, 0, 10, 0, 2, 2, 255, 255, 255, 255, 0, 67, 0, 68, 0, 0, 0, 0];
        ip.extend(&a);
        let (kind, l) = reply(payload(&ip).unwrap(), 7, mac).unwrap();
        assert_eq!(kind, 5);
        assert_eq!(l.ip, Ipv4Addr::new(10, 0, 2, 15));
        assert_eq!(l.router, Some(Ipv4Addr::new(10, 0, 2, 2)));
        assert_eq!(l.dns, [Ipv4Addr::new(10, 0, 2, 3), Ipv4Addr::new(1, 1, 1, 1)]);
        assert_eq!(l.bootfile.as_deref(), Some("pxe/boot.efi"));
        assert_eq!(l.next.as_deref(), Some("10.0.2.2"));
        assert!(reply(&a, 8, mac).is_none());
        assert!(reply(&a, 7, [0; 6]).is_none(), "for another MAC");
    }
}
