//! Networking for a boot loader: links up, DHCP, and files by HTTP or TFTP. What is trusted: the README's
//! "Network boot, what is trusted". Without the std feature, only [`http1`].
#![cfg_attr(not(feature = "std"), no_std)]
extern crate alloc;

#[cfg(feature = "std")]
mod dhcp;
#[cfg(feature = "std")]
pub mod dns;
#[cfg(feature = "std")]
pub mod http;
pub mod http1;
#[cfg(feature = "std")]
pub mod tftp;
#[cfg(feature = "std")]
pub mod wpa;

#[cfg(feature = "std")]
pub use dhcp::Lease;

#[cfg(feature = "std")]
use std::{
    fs, io,
    net::Ipv4Addr,
    path::Path,
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};

/// A text file, such as a list of entries: its most bytes, and how long it may take.
#[cfg(feature = "std")]
const TEXT_MAX: u64 = 1 << 20;
#[cfg(feature = "std")]
const TEXT_WAIT: Duration = Duration::from_secs(30);
/// How long a file may take.
#[cfg(feature = "std")]
const FILE_WAIT: Duration = Duration::from_secs(1800);

#[cfg(feature = "std")]
static STATUS: Mutex<String> = Mutex::new(String::new());
#[cfg(feature = "std")]
static LEASE: Mutex<Option<(String, Lease)>> = Mutex::new(None);

/// For the menu: what the network is doing.
#[cfg(feature = "std")]
pub fn status() -> String {
    STATUS.lock().map(|s| s.clone()).unwrap_or_default()
}

#[cfg(feature = "std")]
fn set(s: String) {
    if let Ok(mut st) = STATUS.lock() {
        *st = s;
    }
}

/// [`http1::split`], its error one that names the URL.
#[cfg(feature = "std")]
fn split<'a>(url: &'a str, scheme: &str, port: u16) -> io::Result<(String, u16, &'a str)> {
    let what = |bad| match bad {
        http1::Bad::Scheme => format!("only {scheme}://"),
        http1::Bad::Port => "port".into(),
        http1::Bad::Host => "host".into(),
    };
    http1::split(url, scheme, port)
        .map_err(|b| io::Error::new(io::ErrorKind::InvalidInput, format!("{url}: {}", what(b))))
}

/// From /dev/urandom, which does not wait for the pool early in boot as getrandom(2) may.
#[cfg(feature = "std")]
fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    io::Read::read_exact(&mut fs::File::open("/dev/urandom")?, &mut b)?;
    Ok(b)
}

/// What `get` writes, into the file `to`; a partial one is removed.
#[cfg(feature = "std")]
fn save(to: &Path, get: impl FnOnce(&mut dyn io::Write) -> io::Result<u64>) -> io::Result<u64> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    let mut out = io::BufWriter::new(fs::File::create(to)?);
    let r = get(&mut out).and_then(|n| io::Write::flush(&mut out).map(|_| n));
    if r.is_err() {
        let _ = fs::remove_file(to);
    }
    r
}

/// The interface and lease once there is one.
#[cfg(feature = "std")]
pub fn lease() -> Option<(String, Lease)> {
    LEASE.lock().ok()?.clone()
}

/// Ethernet and Wi-Fi interfaces, not bridges or tunnels; a paravirtual
/// one (unkernel's) has no device in sysfs.
#[cfg(feature = "std")]
fn ethernet(p: &Path) -> bool {
    fs::read_to_string(p.join("type")).is_ok_and(|t| t.trim() == "1")
        && !p.join("bridge").exists()
        && !p.join("tun_flags").exists()
}

/// The Ethernet and Wi-Fi interfaces `keep` takes by their directories in sysfs, in the order of their names.
#[cfg(feature = "std")]
fn interfaces(keep: impl Fn(&Path) -> bool) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| ethernet(&e.path()) && keep(&e.path()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The Ethernet and Wi-Fi interfaces nothing else has given an address.
#[cfg(feature = "std")]
fn links() -> Vec<String> {
    interfaces(|_| true).into_iter().filter(|i| !addressed(i)).collect()
}

/// The Wi-Fi ones of them.
#[cfg(feature = "std")]
pub fn wireless() -> Vec<String> {
    interfaces(|p| p.join("wireless").exists()).into_iter().filter(|i| !addressed(i)).collect()
}

/// A wired link with a cable in, if any. The menu's icons each ask every second: looked for twice a second at most.
#[cfg(feature = "std")]
pub fn wired() -> Option<String> {
    static LAST: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if let Some((at, w)) = &*last
        && at.elapsed() < Duration::from_millis(500)
    {
        return w.clone();
    }
    let cabled = |p: &Path| fs::read_to_string(p.join("carrier")).is_ok_and(|c| c.trim() == "1");
    let w = interfaces(|p| !p.join("wireless").exists() && cabled(p)).into_iter().next();
    *last = Some((Instant::now(), w.clone()));
    w
}

/// Brings the links up and takes the first lease one gets within `wait`,
/// waiting for a driver and a cable or an association meanwhile.
#[cfg(feature = "std")]
pub fn up(wait: Duration) -> Option<(String, Lease)> {
    let end = Instant::now() + wait;
    let mut tried = vec![];
    while Instant::now() < end {
        for i in links() {
            if !tried.contains(&i) {
                let _ = link_up(&i);
                tried.push(i);
            }
        }
        let cabled = tried
            .iter()
            .find(|i| fs::read_to_string(format!("/sys/class/net/{i}/carrier")).is_ok_and(|c| c.trim() == "1"));
        if let Some(i) = cabled.cloned() {
            set(format!("{i}: asking for an address"));
            // A DHCP exchange takes a while: a few seconds, if the caller has as long.
            let left = end.saturating_duration_since(Instant::now()).max(Duration::from_secs(4).min(wait));
            match configure(&i, left) {
                Ok(l) => {
                    set(format!("{i}: {}", l.ip));
                    *LEASE.lock().unwrap() = Some((i.clone(), l.clone()));
                    return Some((i, l));
                }
                Err(e) => set(format!("{i}: {e}")),
            }
        } else if !tried.is_empty() {
            set("no link".into());
        }
        sleep(Duration::from_millis(250));
    }
    None
}

#[cfg(feature = "std")]
fn configure(i: &str, wait: Duration) -> io::Result<Lease> {
    let (index, mac) = (index(i)?, mac(i)?);
    let l = dhcp::lease(index, mac, wait)?;
    set_addr(i, libc::SIOCSIFADDR, l.ip)?;
    set_addr(i, libc::SIOCSIFNETMASK, l.mask)?;
    if let Some(r) = l.router {
        default_route(i, r)?;
    }
    let ns: String = l.dns.iter().map(|d| format!("nameserver {d}\n")).collect();
    fs::create_dir_all("/etc").ok();
    let _ = fs::write("/etc/resolv.conf", ns);
    Ok(l)
}

#[cfg(feature = "std")]
fn index(i: &str) -> io::Result<i32> {
    fs::read_to_string(format!("/sys/class/net/{i}/ifindex"))?.trim().parse().map_err(io::Error::other)
}

#[cfg(feature = "std")]
pub fn mac(i: &str) -> io::Result<[u8; 6]> {
    let s = fs::read_to_string(format!("/sys/class/net/{i}/address"))?;
    let b: Vec<u8> = s.trim().split(':').filter_map(|x| u8::from_str_radix(x, 16).ok()).collect();
    b.try_into().map_err(|_| io::Error::other(format!("{i}: no MAC address")))
}

#[cfg(feature = "std")]
fn ifreq(i: &str) -> libc::ifreq {
    let mut r: libc::ifreq = unsafe { std::mem::zeroed() };
    for (d, s) in r.ifr_name.iter_mut().zip(i.bytes().take(libc::IFNAMSIZ - 1)) {
        *d = s as libc::c_char;
    }
    r
}

#[cfg(feature = "std")]
fn ioctl(req: libc::Ioctl, arg: *mut libc::c_void) -> io::Result<()> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let r = unsafe { libc::ioctl(fd, req, arg) };
    let e = io::Error::last_os_error();
    unsafe { libc::close(fd) };
    if r < 0 { Err(e) } else { Ok(()) }
}

#[cfg(feature = "std")]
fn addressed(i: &str) -> bool {
    let mut r = ifreq(i);
    ioctl(libc::SIOCGIFADDR as _, (&raw mut r).cast()).is_ok()
}

#[cfg(feature = "std")]
fn link_up(i: &str) -> io::Result<()> {
    let mut r = ifreq(i);
    ioctl(libc::SIOCGIFFLAGS as _, (&raw mut r).cast())?;
    unsafe { r.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short };
    ioctl(libc::SIOCSIFFLAGS as _, (&raw mut r).cast())
}

#[cfg(feature = "std")]
fn sin(a: Ipv4Addr) -> libc::sockaddr_in {
    let mut s: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    s.sin_family = libc::AF_INET as _;
    s.sin_addr.s_addr = u32::from(a).to_be();
    s
}

#[cfg(feature = "std")]
fn set_addr(i: &str, req: libc::c_ulong, a: Ipv4Addr) -> io::Result<()> {
    let mut r = ifreq(i);
    // The union's sockaddr is as big as a sockaddr_in, and aligned for one.
    unsafe { (&raw mut r.ifr_ifru.ifru_addr).cast::<libc::sockaddr_in>().write(sin(a)) };
    ioctl(req as _, (&raw mut r).cast())
}

/// struct rtentry, which the libc crate has for musl only; its sockaddrs as the sockaddr_ins they hold.
#[repr(C)]
#[cfg(feature = "std")]
struct RtEntry {
    pad1: libc::c_ulong,
    dst: libc::sockaddr_in,
    gateway: libc::sockaddr_in,
    genmask: libc::sockaddr_in,
    flags: libc::c_ushort,
    pad2: libc::c_short,
    pad3: libc::c_ulong,
    pad4: *mut libc::c_void,
    metric: libc::c_short,
    dev: *mut libc::c_char,
    mtu: libc::c_ulong,
    window: libc::c_ulong,
    irtt: libc::c_ushort,
}

#[cfg(feature = "std")]
fn default_route(i: &str, via: Ipv4Addr) -> io::Result<()> {
    let mut dev = ifreq(i).ifr_name;
    let mut rt = RtEntry {
        pad1: 0,
        dst: sin(Ipv4Addr::UNSPECIFIED),
        gateway: sin(via),
        genmask: sin(Ipv4Addr::UNSPECIFIED),
        flags: (libc::RTF_UP | libc::RTF_GATEWAY) as _,
        pad2: 0,
        pad3: 0,
        pad4: std::ptr::null_mut(),
        metric: 0,
        dev: dev.as_mut_ptr(),
        mtu: 0,
        window: 0,
        irtt: 0,
    };
    match ioctl(libc::SIOCADDRT as _, (&raw mut rt).cast()) {
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        r => r,
    }
}
