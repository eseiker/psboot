//! A psboot plugin: https:// URLs for network boot, the server checked against webpki's roots and the PEM
//! certificates in /etc/psboot/certs (from a plugin; under Secure Boot only from a signed one).
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};
use core::time::Duration;
use psboot_plugin::{self as host, GetError, Status};
use psboot_url::{Head, is_header};
use rustix::fd::OwnedFd;
use rustix::fs::{self, Mode, OFlags};
use rustix::net::{self, AddressFamily, RecvFlags, SendFlags, SocketType, sockopt};
use rustls::client::UnbufferedClientConnection;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::unbuffered::{AppDataRecord, ConnectionState, EncodeError, EncryptError, UnbufferedStatus};

const LINE: usize = 8192;
const HEADERS: usize = 100;
const RECORD: usize = 18 << 10;
const CERTS: &str = "/etc/psboot/certs";
const REDIRECTS: usize = 3;
const TIMEOUT: Duration = Duration::from_secs(30);
/// The whole download's: a server that sends a byte now and then does not hold the boot menu forever.
const DEADLINE: Duration = Duration::from_secs(1800);

struct Https;

psboot_plugin::plugin!(Https);

impl host::Plugin for Https {
    fn get(&self, url: &str, to: &str, max: u64, headers: &[String]) -> Option<Result<u64, GetError>> {
        url.starts_with("https://").then(|| download(url, to, max, headers))
    }
}

fn err(e: impl core::fmt::Display) -> String {
    e.to_string()
}

fn download(url: &str, to: &str, max: u64, headers: &[String]) -> Result<u64, GetError> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC;
    let out = fs::open(to, flags, Mode::from_raw_mode(0o600)).map_err(err)?;
    let r = fetch(url, &out, max, headers);
    if r.is_err() {
        let _ = fs::unlink(to);
    }
    r
}

/// `https://host[:port]/path?query` as host, port and request target.
fn parse(url: &str) -> Result<(String, u16, String), String> {
    let rest = url.strip_prefix("https://").ok_or("not https://")?;
    // They would end the request line.
    if rest.bytes().any(|c| c <= b' ' || c == 0x7f) {
        return Err("a URL with spaces or control characters".into());
    }
    let rest = rest.split('#').next().unwrap_or_default();
    let (authority, target) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| "a bad port")?),
        None => (authority, 443),
    };
    if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) {
        return Err("a bad host".into());
    }
    Ok((host.to_string(), port, if target.starts_with('/') { target.into() } else { format!("/{target}") }))
}

/// The body of `url` into `out`, `max` bytes at most, asked with `headers` (only of the same host and port);
/// follows REDIRECTS redirects, to https only.
fn fetch(url: &str, out: &OwnedFd, max: u64, headers: &[String]) -> Result<u64, GetError> {
    if !headers.iter().all(|h| is_header(h)) {
        return Err("a header that is not one".into());
    }
    let end = now() + DEADLINE;
    let mut url = url.to_string();
    let (first, first_port, _) = parse(&url)?;
    for _ in 0..=REDIRECTS {
        let (host, port, path) = parse(&url)?;
        let mut c = Conn::open(&host, port, end)?;
        // RFC 9110, 7.2: the port too when it is not the scheme's.
        let authority = if port == 443 { host.clone() } else { format!("{host}:{port}") };
        let mut ask =
            format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: psboot\r\nConnection: close\r\n");
        for h in headers.iter().filter(|_| (&host, port) == (&first, first_port)) {
            ask += &format!("{h}\r\n");
        }
        c.send(format!("{ask}\r\n").as_bytes())?;
        let mut head = Head::new(&c.line()?)?;
        for n in 0.. {
            let l = c.line()?;
            if l.is_empty() {
                break;
            }
            if n == HEADERS {
                return Err("too many headers".into());
            }
            head.header(&l)?;
        }
        if let Some(to) = head.redirect(&url) {
            url = to;
            if !url.starts_with("https://") {
                return Err(format!("redirected to {url}").into());
            }
            continue;
        }
        if head.code != 200 {
            return Err(GetError::Status(Status { code: head.code, authenticate: head.authenticate }));
        }
        return Ok(c.body(out, head.length, head.chunked, max)?);
    }
    Err("too many redirects".into())
}

#[derive(Debug)]
struct Clock;

impl rustls::time_provider::TimeProvider for Clock {
    /// Not before the plugin was built: some machines have no clock that keeps time.
    fn current_time(&self) -> Option<UnixTime> {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Realtime).tv_sec.max(0) as u64;
        let built: u64 = env!("BUILT").parse().unwrap_or(0);
        Some(UnixTime::since_unix_epoch(Duration::from_secs(now.max(built))))
    }
}

fn config() -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    for pem in certs() {
        for c in CertificateDer::pem_slice_iter(&pem).flatten() {
            if let Err(e) = roots.add(c) {
                host::log(&format!("https: a certificate in {CERTS}: {e}"));
            }
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let c = rustls::ClientConfig::builder_with_details(provider, Arc::new(Clock))
        .with_safe_default_protocol_versions()
        .map_err(err)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(c))
}

/// The files in CERTS, 1 MiB each at most.
fn certs() -> Vec<Vec<u8>> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let Ok(dir) = fs::open(CERTS, flags, Mode::empty()) else { return vec![] };
    let Ok(mut d) = fs::Dir::read_from(&dir) else { return vec![] };
    let mut found = vec![];
    while let Some(Ok(e)) = d.read() {
        let name = e.file_name().to_bytes();
        if !name.ends_with(b".pem") {
            continue;
        }
        let Ok(f) = fs::openat(&dir, e.file_name(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) else { continue };
        let mut b = vec![0; 1 << 20];
        let mut n = 0;
        while n < b.len() {
            match rustix::io::read(&f, &mut b[n..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
        }
        b.truncate(n);
        found.push(b);
    }
    found
}

/// A TLS connection, and what it brought that is not read yet.
struct Conn {
    tls: UnbufferedClientConnection,
    fd: OwnedFd,
    /// When the download must be done, on the monotonic clock.
    end: Duration,
    tls_in: Vec<u8>,
    used: usize,
    tls_out: Vec<u8>,
    plain: Vec<u8>,
    at: usize,
    eof: bool,
    /// Closed without TLS close_notify: what came may have been cut.
    cut: bool,
}

impl Conn {
    fn open(host: &str, port: u16, end: Duration) -> Result<Conn, String> {
        let ip: Ipv4Addr = match host.parse() {
            Ok(ip) => ip,
            Err(_) => host::resolve(host)?.parse().map_err(err)?,
        };
        let fd = net::socket(AddressFamily::INET, SocketType::STREAM, None).map_err(err)?;
        wait(&fd, end)?;
        net::connect(&fd, &SocketAddrV4::new(ip, port)).map_err(|e| format!("{host}: {e}"))?;
        let name = ServerName::try_from(host.to_string()).map_err(err)?;
        let tls = UnbufferedClientConnection::new(config()?, name).map_err(err)?;
        Ok(Conn {
            tls,
            fd,
            end,
            tls_in: vec![0; RECORD],
            used: 0,
            tls_out: vec![],
            plain: vec![],
            at: 0,
            eof: false,
            cut: false,
        })
    }

    fn send(&mut self, data: &[u8]) -> Result<(), String> {
        self.drive(Some(data))
    }

    /// Runs TLS until `data` is sent, or with none until it brings something to read or ends.
    fn drive(&mut self, mut data: Option<&[u8]>) -> Result<(), String> {
        loop {
            wait(&self.fd, self.end)?;
            let UnbufferedStatus { mut discard, state } = self.tls.process_tls_records(&mut self.tls_in[..self.used]);
            let (mut more, mut done) = (false, false);
            match state.map_err(|e| format!("TLS: {e}"))? {
                ConnectionState::ReadTraffic(mut r) => {
                    while let Some(rec) = r.next_record() {
                        let AppDataRecord { discard: d, payload } = rec.map_err(|e| format!("TLS: {e}"))?;
                        discard += d;
                        self.plain.extend_from_slice(payload);
                    }
                }
                ConnectionState::EncodeTlsData(mut e) => {
                    let start = self.tls_out.len();
                    self.tls_out.resize(start + RECORD, 0);
                    let n = match e.encode(&mut self.tls_out[start..]) {
                        Err(EncodeError::InsufficientSize(s)) => {
                            self.tls_out.resize(start + s.required_size, 0);
                            e.encode(&mut self.tls_out[start..])
                        }
                        n => n,
                    };
                    self.tls_out.truncate(start + n.map_err(|e| format!("TLS: {e}"))?);
                }
                ConnectionState::TransmitTlsData(t) => {
                    send_all(&self.fd, &self.tls_out)?;
                    self.tls_out.clear();
                    t.done();
                }
                ConnectionState::BlockedHandshake => more = true,
                ConnectionState::WriteTraffic(mut w) => {
                    if let Some(d) = data.take() {
                        let mut b = vec![0; d.len() + 1024];
                        let n = match w.encrypt(d, &mut b) {
                            Err(EncryptError::InsufficientSize(s)) => {
                                b.resize(s.required_size, 0);
                                w.encrypt(d, &mut b)
                            }
                            n => n,
                        };
                        send_all(&self.fd, &b[..n.map_err(|e| format!("TLS: {e}"))?])?;
                    } else if self.at == self.plain.len() && !self.eof {
                        more = true;
                    } else {
                        done = true;
                    }
                }
                ConnectionState::PeerClosed | ConnectionState::Closed => {
                    self.eof = true;
                    if data.is_some() {
                        return Err("the server closed the connection".into());
                    }
                    done = true;
                }
                _ => return Err("TLS: early data".into()),
            }
            if discard > 0 {
                self.tls_in.copy_within(discard..self.used, 0);
                self.used -= discard;
            }
            if done {
                return Ok(());
            }
            if more {
                if self.tls_in.len() < self.used + RECORD {
                    self.tls_in.resize(self.used + RECORD, 0);
                }
                let (n, _) = net::recv(&self.fd, &mut self.tls_in[self.used..], RecvFlags::empty()).map_err(err)?;
                if n == 0 {
                    self.eof = true;
                    self.cut = true;
                    return if data.is_some() { Err("the server closed the connection".into()) } else { Ok(()) };
                }
                self.used += n;
            }
        }
    }

    /// Whether there is something to read.
    fn fill(&mut self) -> Result<bool, String> {
        if self.at < self.plain.len() {
            return Ok(true);
        }
        self.at = 0;
        self.plain.clear();
        if !self.eof {
            self.drive(None)?;
        }
        Ok(self.at < self.plain.len())
    }

    /// The next line, without its end, LINE bytes at most.
    fn line(&mut self) -> Result<String, String> {
        let mut l = vec![];
        loop {
            if !self.fill()? {
                return Err("the answer ends early".into());
            }
            let rest = &self.plain[self.at..];
            let end = rest.iter().position(|&b| b == b'\n');
            let n = end.map_or(rest.len(), |i| i + 1);
            l.extend_from_slice(&rest[..n]);
            self.at += n;
            if l.len() > LINE {
                return Err("a line too long".into());
            }
            if end.is_some() {
                break;
            }
        }
        while l.last().is_some_and(|&b| b == b'\n' || b == b'\r') {
            l.pop();
        }
        String::from_utf8(l).map_err(|_| "a line not UTF-8".into())
    }

    /// Copies `n` bytes (None: to the end) to `out`; how many it did.
    fn copy(&mut self, out: &OwnedFd, n: Option<u64>, max: u64, total: &mut u64) -> Result<u64, String> {
        let mut done = 0;
        while n.is_none_or(|n| done < n) && self.fill()? {
            let rest = &self.plain[self.at..];
            let k = n.map_or(rest.len(), |n| rest.len().min((n - done) as usize));
            *total += k as u64;
            if *total > max {
                return Err("too big".into());
            }
            write_all(out, &rest[..k])?;
            self.at += k;
            done += k as u64;
        }
        Ok(done)
    }

    fn body(&mut self, out: &OwnedFd, len: Option<u64>, chunked: bool, max: u64) -> Result<u64, String> {
        let mut total = 0;
        if !chunked {
            let n = self.copy(out, len, max, &mut total)?;
            return match len {
                Some(l) if n < l => Err("the answer ends early".into()),
                // Its end is where the server closed: without close_notify, maybe not where it meant to.
                None if self.cut => Err("the answer ends without TLS close_notify, maybe cut".into()),
                _ => Ok(total),
            };
        }
        loop {
            let l = self.line()?;
            let size = l.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| "a bad chunk")?;
            if size == 0 {
                return Ok(total);
            }
            if self.copy(out, Some(size), max, &mut total)? < size {
                return Err("the answer ends early".into());
            }
            self.line()?;
        }
    }
}

/// The socket's timeouts: TIMEOUT, or less where `end` is sooner.
fn wait(fd: &OwnedFd, end: Duration) -> Result<(), String> {
    let left = end.saturating_sub(now());
    if left.is_zero() {
        return Err("timed out".into());
    }
    for t in [sockopt::Timeout::Recv, sockopt::Timeout::Send] {
        sockopt::set_socket_timeout(fd, t, Some(left.min(TIMEOUT))).map_err(err)?;
    }
    Ok(())
}

fn now() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

fn send_all(fd: &OwnedFd, mut b: &[u8]) -> Result<(), String> {
    while !b.is_empty() {
        b = &b[net::send(fd, b, SendFlags::NOSIGNAL).map_err(err)?..];
    }
    Ok(())
}

fn write_all(fd: &OwnedFd, mut b: &[u8]) -> Result<(), String> {
    while !b.is_empty() {
        b = &b[rustix::io::write(fd, b).map_err(err)?..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("https://boot.lan:8443/a/b").unwrap(), ("boot.lan".into(), 8443, "/a/b".into()));
        assert_eq!(parse("https://boot.lan").unwrap(), ("boot.lan".into(), 443, "/".into()));
        assert!(parse("https://a/b\r\nX: y").is_err());
        assert_eq!(parse("https://boot.lan?q#f").unwrap(), ("boot.lan".into(), 443, "/?q".into()));
        assert_eq!(parse("https://h/a?b=c/d#f").unwrap().2, "/a?b=c/d");
        assert!(parse("https://u@h/").is_err() && parse("https:///x").is_err());
        let to = |base, location: &str| {
            let mut h = Head::new("HTTP/1.1 302 Found").unwrap();
            h.header(&format!("Location: {location}")).unwrap();
            h.redirect(base).unwrap()
        };
        assert_eq!(to("https://a/b/c.txt", "d"), "https://a/b/d");
        assert_eq!(to("https://a/b/c.txt", "/d"), "https://a/d");
        assert_eq!(to("https://a/b", "http://x/"), "http://x/");
        assert_eq!(to("https://a/b/c", "/login?next=https://a/b/c"), "https://a/login?next=https://a/b/c");
        assert_eq!(to("https://a/b/c", "//cdn.a/x"), "https://cdn.a/x");
    }

    #[test]
    fn headers_and_deadline() {
        let to = std::env::temp_dir().join(format!("psboot-https-{}", std::process::id()));
        let r = download("https://127.0.0.1:1/", to.to_str().unwrap(), 1, &["A: b\r\nC: d".into()]);
        assert!(matches!(r, Err(GetError::Other(e)) if e == "a header that is not one"));
        let fd = net::socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
        assert!(wait(&fd, now() + TIMEOUT).is_ok());
        assert_eq!(wait(&fd, now()), Err("timed out".into()));
    }

    /// PSBOOT_TEST_URL=https://127.0.0.1:.../file, its CA in /etc/psboot/certs.
    #[test]
    #[ignore]
    fn server() {
        let url = std::env::var("PSBOOT_TEST_URL").unwrap();
        let to = "/tmp/psboot-https-test";
        let r = download(&url, to, 1 << 30, &[]);
        assert!(r.is_ok(), "{r:?}");
    }
}
