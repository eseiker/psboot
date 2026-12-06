//! TFTP (RFC 1350) reads, with the block size and transfer size options (RFC 2348, 2349): PXE's boot files.
use std::io::{self, Write};
use std::net::{SocketAddr, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

/// The block size asked for: an Ethernet frame's worth.
const BLOCK: usize = 1468;
const DEFAULT_BLOCK: usize = 512;
const RESEND: Duration = Duration::from_secs(1);
const TRIES: u32 = 5;

/// `tftp://host[:port]/path` split up; the path has no leading `/`, as RFC 3617 has it.
fn parse(url: &str) -> io::Result<(String, u16, String)> {
    let (host, port, rest) = crate::split(url, "tftp", 69)?;
    let path = rest.strip_prefix('/').filter(|p| !p.is_empty());
    let path = path.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{url}: no file")))?;
    Ok((host, port, path.to_string()))
}

fn rrq(path: &str) -> Vec<u8> {
    let mut b = vec![0, 1];
    for s in [path, "octet", "blksize", &BLOCK.to_string(), "tsize", "0"] {
        b.extend(s.as_bytes());
        b.push(0);
    }
    b
}

/// The block size and transfer size an OACK names; a block size that is no number is 0.
fn oack(b: &[u8]) -> (usize, Option<u64>) {
    let words: Vec<String> = b.split(|&c| c == 0).map(|w| String::from_utf8_lossy(w).to_ascii_lowercase()).collect();
    let (mut size, mut total) = (DEFAULT_BLOCK, None);
    for p in words.chunks_exact(2) {
        match p[0].as_str() {
            "blksize" => size = p[1].parse().unwrap_or(0),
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

fn too_big() -> io::Error {
    io::Error::other("too big for memory")
}

/// The file at `url`, of `max` bytes at most, written to `out` within `wait`.
fn get(url: &str, out: &mut dyn Write, max: u64, wait: Duration) -> io::Result<u64> {
    let (host, port, path) = parse(url)?;
    let server = SocketAddr::from((crate::dns::resolve(&host)?, port));
    let end = Instant::now() + wait;
    let s = UdpSocket::bind("0.0.0.0:0")?;
    let mut last = rrq(&path);
    let mut to = server;
    // The server answers from a port of its own (its TID), which takes the rest.
    let mut tid: Option<SocketAddr> = None;
    let (mut size, mut next, mut total) = (DEFAULT_BLOCK, 1u16, 0u64);
    let mut buf = vec![0u8; 65536];
    let mut misses = 0;
    s.send_to(&last, to)?;
    let mut resend = Instant::now() + RESEND;
    loop {
        let now = Instant::now();
        if now >= end {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "TFTP: took too long"));
        }
        if now >= resend {
            misses += 1;
            if misses == TRIES {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "TFTP: no answer"));
            }
            s.send_to(&last, to)?;
            resend = now + RESEND;
            continue;
        }
        s.set_read_timeout(Some(resend.min(end) - now))?;
        let (n, from) = match s.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        };
        // Anyone else's packets change nothing, not even when to send again.
        if from.ip() != server.ip() || tid.is_some_and(|t| t != from) {
            continue;
        }
        let b = &buf[..n];
        match b.get(..2) {
            Some([0, 5]) => return Err(error(b)),
            Some([0, 6]) if tid.is_none() => {
                let (blksize, tsize) = oack(&b[2..]);
                (tid, to) = (Some(from), from);
                if !(8..=BLOCK).contains(&blksize) {
                    // Error 8: the options are refused (RFC 2347).
                    let _ = s.send_to(b"\0\x05\0\x08blksize\0", to);
                    return Err(io::Error::other(format!("TFTP: a block size of {blksize}")));
                }
                if tsize.is_some_and(|t| t > max) {
                    return Err(too_big());
                }
                size = blksize;
                last = vec![0, 4, 0, 0];
            }
            Some([0, 3]) if b.len() >= 4 => {
                (tid, to) = (Some(from), from);
                let block = u16::from_be_bytes([b[2], b[3]]);
                if block != next {
                    // The last block again: its ack was lost.
                    if block == next.wrapping_sub(1) {
                        s.send_to(&last, to)?;
                    }
                    continue;
                }
                let data = &b[4..];
                total += data.len() as u64;
                if total > max {
                    return Err(too_big());
                }
                out.write_all(data)?;
                last = vec![0, 4, b[2], b[3]];
                next = next.wrapping_add(1);
                if data.len() < size {
                    s.send_to(&last, to)?;
                    return Ok(total);
                }
            }
            _ => continue,
        }
        s.send_to(&last, to)?;
        misses = 0;
        resend = Instant::now() + RESEND;
    }
}

/// `url` into the file `to`, `max` bytes at most, within half an hour; a partial one is removed.
pub fn file(url: &str, to: &Path, max: u64) -> io::Result<u64> {
    crate::save(to, |out| get(url, out, max, Duration::from_secs(1800)))
}

/// A text file: 1 MiB at most, within 30 s.
pub fn text(url: &str) -> io::Result<String> {
    let mut b = vec![];
    get(url, &mut b, 1 << 20, Duration::from_secs(30))?;
    String::from_utf8(b).map_err(|_| io::Error::other(format!("{url}: not text")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const DATA: &[u8] = b"0123456789abcdefghij";

    #[test]
    fn urls() {
        assert_eq!(parse("tftp://10.0.2.2/pxe/pxelinux.0").unwrap(), ("10.0.2.2".into(), 69, "pxe/pxelinux.0".into()));
        assert_eq!(parse("tftp://h:6969/a").unwrap().1, 6969);
        assert!(parse("tftp://h").is_err() && parse("tftp://h/").is_err());
    }

    /// A server that sends `data` from a port of its own, in blocks of `blksize` when it says one, else of 512;
    /// the second block twice.
    fn serve(data: &'static [u8], blksize: Option<usize>) -> u16 {
        let l = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        thread::spawn(move || {
            let mut b = [0u8; 1500];
            let (n, client) = l.recv_from(&mut b).unwrap();
            assert!(b[..n].starts_with(b"\0\x01a/b\0octet\0blksize\0"));
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            if let Some(size) = blksize {
                s.send_to(format!("\0\x06blksize\0{size}\0tsize\0{}\0", data.len()).as_bytes(), client).unwrap();
                s.recv_from(&mut b).unwrap();
            }
            let size = blksize.unwrap_or(DEFAULT_BLOCK);
            let blocks: Vec<&[u8]> =
                data.chunks(size).chain(if data.len().is_multiple_of(size) { Some(&[][..]) } else { None }).collect();
            for (i, d) in blocks.iter().enumerate() {
                let mut p = vec![0, 3];
                p.extend(((i + 1) as u16).to_be_bytes());
                p.extend(*d);
                s.send_to(&p, client).unwrap();
                if i == 0 {
                    // Another port's block, which the client is to ignore.
                    UdpSocket::bind("127.0.0.1:0").unwrap().send_to(b"\0\x03\0\x02xx", client).unwrap();
                }
                if i == 1 {
                    s.send_to(&p, client).unwrap();
                }
                let ack = [&[0, 4][..], &((i + 1) as u16).to_be_bytes()].concat();
                while s.recv_from(&mut b).is_ok_and(|(n, _)| b[..n] != ack) {}
            }
        });
        port
    }

    #[test]
    fn reads() {
        let url = |port| format!("tftp://127.0.0.1:{port}/a/b");
        let wait = Duration::from_secs(5);
        let mut out = vec![];
        assert_eq!(get(&url(serve(DATA, Some(8))), &mut out, 100, wait).unwrap(), 20);
        assert_eq!(out, DATA);
        let mut out = vec![];
        assert_eq!(get(&url(serve(DATA, None)), &mut out, 100, wait).unwrap(), 20);
        assert_eq!(out, DATA);
        assert!(get(&url(serve(DATA, Some(8))), &mut vec![], 15, wait).is_err());
        let e = get(&url(serve(DATA, Some(4))), &mut vec![], 100, wait).unwrap_err();
        assert_eq!(e.to_string(), "TFTP: a block size of 4");
    }

    #[test]
    fn file_is_whole() {
        let to = std::env::temp_dir().join(format!("psboot-tftp-{}/f", std::process::id()));
        assert_eq!(file(&format!("tftp://127.0.0.1:{}/a/b", serve(DATA, Some(8))), &to, 100).unwrap(), 20);
        assert_eq!(std::fs::read(&to).unwrap(), DATA);
        std::fs::remove_dir_all(to.parent().unwrap()).unwrap();
    }
}
