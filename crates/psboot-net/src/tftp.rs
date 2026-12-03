//! TFTP (RFC 1350) reads, with the block size and transfer size options (RFC 2348, 2349): PXE's boot files.
use std::fs::{self, File};
use std::io::{self, Write};
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::time::Duration;

const BLOCK: usize = 1468;
const TRIES: u32 = 5;

/// `tftp://host[:port]/path` split up; the path has no leading `/`, as RFC 3617 has it.
pub fn parse(url: &str) -> io::Result<(String, u16, String)> {
    let rest = url.strip_prefix("tftp://").ok_or_else(|| io::Error::other(format!("{url}: only tftp://")))?;
    let (hostport, path) = rest.split_once('/').ok_or_else(|| io::Error::other(format!("{url}: no file")))?;
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| io::Error::other(format!("{url}: port")))?),
        None => (hostport, 69),
    };
    Ok((host.to_string(), port, path.to_string()))
}

fn rrq(path: &str) -> Vec<u8> {
    let mut b = vec![0, 1];
    for s in [path, "octet", "blksize", &BLOCK.to_string(), "tsize", "0"] {
        b.extend(s.as_bytes());
        b.push(0);
    }
    b
}

/// The options an OACK names: block size and transfer size.
fn oack(b: &[u8]) -> (usize, Option<u64>) {
    let words: Vec<String> = b.split(|&c| c == 0).map(|w| String::from_utf8_lossy(w).to_ascii_lowercase()).collect();
    let (mut size, mut total) = (512, None);
    for p in words.chunks_exact(2) {
        match p[0].as_str() {
            "blksize" => size = p[1].parse().unwrap_or(512),
            "tsize" => total = p[1].parse().ok(),
            _ => {}
        }
    }
    (size, total)
}

fn error(b: &[u8]) -> io::Error {
    let code = b.get(2..4).map_or(0, |c| u16::from_be_bytes([c[0], c[1]]));
    let text = String::from_utf8_lossy(b.get(4..).unwrap_or_default().split(|&c| c == 0).next().unwrap_or_default());
    let kind = if code == 1 { io::ErrorKind::NotFound } else { io::ErrorKind::Other };
    io::Error::new(kind, format!("TFTP: {text}"))
}

/// The file at `url`, of `max` bytes at most, written to `out`.
pub fn get(url: &str, out: &mut dyn Write, max: u64) -> io::Result<u64> {
    let (host, port, path) = parse(url)?;
    let server: SocketAddr =
        (host.as_str(), port).to_socket_addrs()?.find(|a| a.is_ipv4()).ok_or_else(|| io::Error::other("no address"))?;
    let s = UdpSocket::bind("0.0.0.0:0")?;
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut last = rrq(&path);
    let mut to = server;
    // The server answers from a port of its own (its TID), which takes the rest.
    let mut tid: Option<SocketAddr> = None;
    let (mut size, mut next, mut total) = (512, 1u16, 0u64);
    let mut buf = vec![0u8; 65536];
    let mut misses = 0;
    loop {
        s.send_to(&last, to)?;
        let (n, from) = match s.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                misses += 1;
                if misses == TRIES {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "TFTP: no answer"));
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        if from.ip() != server.ip() || tid.is_some_and(|t| t != from) {
            continue;
        }
        let b = &buf[..n];
        match b.get(..2) {
            Some([0, 5]) => return Err(error(b)),
            Some([0, 6]) if tid.is_none() => {
                (size, tid, to) = (oack(&b[2..]).0, Some(from), from);
                if oack(&b[2..]).1.is_some_and(|t| t > max) {
                    return Err(io::Error::other("too big for memory"));
                }
                last = vec![0, 4, 0, 0];
            }
            Some([0, 3]) if b.len() >= 4 => {
                (tid, to) = (Some(from), from);
                let block = u16::from_be_bytes([b[2], b[3]]);
                if block == next {
                    let data = &b[4..];
                    total += data.len() as u64;
                    if total > max {
                        return Err(io::Error::other("too big for memory"));
                    }
                    out.write_all(data)?;
                    last = vec![0, 4, b[2], b[3]];
                    next = next.wrapping_add(1);
                    if data.len() < size {
                        s.send_to(&last, to)?;
                        return Ok(total);
                    }
                }
            }
            _ => continue,
        }
        misses = 0;
    }
}

/// `url` into the file `to`, `max` bytes at most; a partial one is removed.
pub fn file(url: &str, to: &Path, max: u64) -> io::Result<u64> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    let r = get(url, &mut io::BufWriter::new(File::create(to)?), max);
    if r.is_err() {
        let _ = fs::remove_file(to);
    }
    r
}

/// A text file: 1 MiB at most.
pub fn text(url: &str) -> io::Result<String> {
    let mut b = vec![];
    get(url, &mut b, 1 << 20)?;
    String::from_utf8(b).map_err(|_| io::Error::other(format!("{url}: not text")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn urls() {
        assert_eq!(parse("tftp://10.0.2.2/pxe/pxelinux.0").unwrap(), ("10.0.2.2".into(), 69, "pxe/pxelinux.0".into()));
        assert_eq!(parse("tftp://h:6969/a").unwrap().1, 6969);
        assert!(parse("tftp://h").is_err());
    }

    /// A server that sends `data` in blocks of 4 from a port of its own, the second block twice.
    fn serve(data: &'static [u8], options: bool) -> u16 {
        let l = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        thread::spawn(move || {
            let mut b = [0u8; 1500];
            let (n, client) = l.recv_from(&mut b).unwrap();
            assert!(b[..n].starts_with(b"\0\x01a/b\0octet\0blksize\0"));
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            let size = if options { 4 } else { 512 };
            if options {
                s.send_to(b"\0\x06blksize\x004\0tsize\x0010\0", client).unwrap();
                s.recv_from(&mut b).unwrap();
            }
            let blocks: Vec<&[u8]> =
                data.chunks(size).chain(if data.len().is_multiple_of(size) { Some(&[][..]) } else { None }).collect();
            for (i, d) in blocks.iter().enumerate() {
                let mut p = vec![0, 3];
                p.extend(((i + 1) as u16).to_be_bytes());
                p.extend(*d);
                s.send_to(&p, client).unwrap();
                if i == 1 {
                    s.send_to(&p, client).unwrap();
                }
                let (n, _) = s.recv_from(&mut b).unwrap();
                assert_eq!(&b[..n], [&[0, 4][..], &((i + 1) as u16).to_be_bytes()].concat());
            }
        });
        port
    }

    #[test]
    fn reads() {
        let mut out = vec![];
        let port = serve(b"0123456789", true);
        assert_eq!(get(&format!("tftp://127.0.0.1:{port}/a/b"), &mut out, 100).unwrap(), 10);
        assert_eq!(out, b"0123456789");
        let mut out = vec![];
        let port = serve(b"0123456789", false);
        assert_eq!(get(&format!("tftp://127.0.0.1:{port}/a/b"), &mut out, 100).unwrap(), 10);
        let port = serve(b"0123456789", true);
        assert!(get(&format!("tftp://127.0.0.1:{port}/a/b"), &mut vec![], 5).is_err());
    }
}
