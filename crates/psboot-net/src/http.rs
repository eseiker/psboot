//! HTTP/1.0 GET. Servers should answer it without chunks; some chunk anyway.
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

/// `http://host[:port]/path` split up.
pub fn parse(url: &str) -> io::Result<(String, u16, String)> {
    let rest = url.strip_prefix("http://").ok_or_else(|| io::Error::other(format!("{url}: only http://")))?;
    let (hostport, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| io::Error::other(format!("{url}: port")))?),
        None => (hostport, 80),
    };
    Ok((host.to_string(), port, path))
}

/// `rel` as a link on the page at `base` would take it.
pub fn join(base: &str, rel: &str) -> String {
    if rel.contains("://") {
        return rel.into();
    }
    let root = base.find("://").map_or(0, |i| i + 3);
    let host_end = base[root..].find('/').map_or(base.len(), |i| root + i);
    if rel.starts_with('/') {
        return format!("{}{rel}", &base[..host_end]);
    }
    let dir = base.rfind('/').filter(|&i| i >= host_end).map_or(base.len(), |i| i + 1);
    let dir = if dir == base.len() && host_end == base.len() { format!("{base}/") } else { base[..dir].to_string() };
    format!("{dir}{rel}")
}

/// The body of `url`, written to `out`; follows up to three redirects.
pub fn get(url: &str, out: &mut dyn Write) -> io::Result<u64> {
    let mut url = url.to_string();
    for _ in 0..4 {
        let (host, port, path) = parse(&url)?;
        let ip = crate::dns::resolve(&host)?;
        let mut s = TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(10))?;
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        s.write_all(format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: psboot\r\n\r\n").as_bytes())?;
        let mut r = BufReader::new(s);
        let mut line = String::new();
        r.read_line(&mut line)?;
        let code: u16 = line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let (mut location, mut chunked) = (None, false);
        loop {
            line.clear();
            if r.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
            let Some((k, v)) = line.split_once(':') else { continue };
            if k.eq_ignore_ascii_case("location") {
                location = Some(join(&url, v.trim()));
            } else if k.eq_ignore_ascii_case("transfer-encoding") {
                chunked = v.trim().eq_ignore_ascii_case("chunked");
            }
        }
        match (code, location) {
            (200, _) if chunked => return unchunk(&mut r, out),
            (200, _) => return io::copy(&mut r, out),
            (301 | 302 | 303 | 307 | 308, Some(l)) => url = l,
            _ => return Err(io::Error::other(format!("{url}: HTTP {code}"))),
        }
    }
    Err(io::Error::other(format!("{url}: too many redirects")))
}

/// A chunked body: hex sizes, each chunk, a zero size.
fn unchunk(r: &mut impl BufRead, out: &mut dyn Write) -> io::Result<u64> {
    let mut total = 0;
    let mut line = String::new();
    loop {
        line.clear();
        r.read_line(&mut line)?;
        let hex = line.split(';').next().unwrap_or("").trim();
        let n = u64::from_str_radix(hex, 16).map_err(|_| io::Error::other(format!("chunk size {hex:?}")))?;
        if n == 0 {
            return Ok(total);
        }
        let got = io::copy(&mut r.take(n), out)?;
        if got < n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        total += n;
        r.read_line(&mut line)?;
    }
}

pub fn text(url: &str) -> io::Result<String> {
    let mut b = vec![];
    get(url, &mut b)?;
    let mut s = String::new();
    (&b[..]).read_to_string(&mut s)?;
    Ok(s)
}

pub fn file(url: &str, to: &Path) -> io::Result<u64> {
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    get(url, &mut File::create(to)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn urls() {
        assert_eq!(parse("http://10.0.2.2:8080/a/b").unwrap(), ("10.0.2.2".into(), 8080, "/a/b".into()));
        assert_eq!(parse("http://boot.lan").unwrap(), ("boot.lan".into(), 80, "/".into()));
        assert!(parse("https://x/").is_err());
        assert_eq!(join("http://h/p/entries.txt", "e/1.conf"), "http://h/p/e/1.conf");
        assert_eq!(join("http://h/p/entries.txt", "/k"), "http://h/k");
        assert_eq!(join("http://h", "x"), "http://h/x");
        assert_eq!(join("http://h/p/", "http://o/y"), "http://o/y");
    }

    #[test]
    fn redirect_then_chunked_body() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (i, s) in l.incoming().take(2).enumerate() {
                let mut s = s.unwrap();
                let mut req = vec![];
                let mut b = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let n = s.read(&mut b).unwrap();
                    req.extend(&b[..n]);
                }
                let r = if i == 0 {
                    "HTTP/1.0 302 Found\r\nLocation: /b\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nbo\r\n2;x=y\r\ndy\r\n0\r\n\r\n"
                };
                s.write_all(r.as_bytes()).unwrap();
            }
        });
        assert_eq!(text(&format!("http://127.0.0.1:{port}/a")).unwrap(), "body");
    }
}
