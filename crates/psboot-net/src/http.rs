//! HTTP/1.0 GET. Servers should answer it without chunks; some chunk anyway.
//! A server is not trusted with psboot's memory or time: lines, headers, bodies and the whole answer have bounds.
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

const LINE: u64 = 8192;
const HEADERS: usize = 100;

/// The connection until `.1`: no read waits past it, or longer than 30 s.
struct Timed(TcpStream, Instant);

impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.0.set_read_timeout(Some(left.min(Duration::from_secs(30))))?;
        self.0.read(b)
    }
}

/// The next line, of LINE bytes at most.
fn line(r: &mut impl BufRead, to: &mut String) -> io::Result<usize> {
    to.clear();
    let n = r.take(LINE).read_line(to)?;
    if n as u64 == LINE && !to.ends_with('\n') { Err(io::Error::other("a line too long")) } else { Ok(n) }
}

fn too_big() -> io::Error {
    io::Error::other("too big")
}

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

/// The body of `url`, of `max` bytes at most, written to `out` within `wait`, asked with `headers` ("Name: value"),
/// which do not follow a redirect to another host; follows up to three redirects. An answer that is not 200 is the
/// error `HTTP <code>`, with `: <WWW-Authenticate>` when the server asks for one.
pub fn get(url: &str, out: &mut dyn Write, max: u64, wait: Duration, headers: &[String]) -> io::Result<u64> {
    let mut url = url.to_string();
    let end = Instant::now() + wait;
    let first = parse(url.as_str())?.0;
    for _ in 0..4 {
        let (host, port, path) = parse(&url)?;
        let ip = crate::dns::resolve(&host)?;
        let left = end.saturating_duration_since(Instant::now());
        let connect = left.clamp(Duration::from_millis(1), Duration::from_secs(10));
        let mut s = TcpStream::connect_timeout(&(ip, port).into(), connect)?;
        let mut ask = format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: psboot\r\n");
        for h in headers.iter().filter(|_| host == first) {
            ask += &format!("{h}\r\n");
        }
        s.write_all(format!("{ask}\r\n").as_bytes())?;
        let mut r = BufReader::new(Timed(s, end));
        let mut l = String::new();
        line(&mut r, &mut l)?;
        let code: u16 = l.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let (mut location, mut chunked, mut length, mut auth) = (None, false, None, None);
        for n in 0.. {
            if line(&mut r, &mut l)? == 0 || l.trim().is_empty() {
                break;
            }
            if n == HEADERS {
                return Err(io::Error::other(format!("{url}: too many headers")));
            }
            let Some((k, v)) = l.split_once(':') else { continue };
            if k.eq_ignore_ascii_case("location") {
                location = Some(join(&url, v.trim()));
            } else if k.eq_ignore_ascii_case("transfer-encoding") {
                chunked = v.trim().eq_ignore_ascii_case("chunked");
            } else if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse::<u64>().ok();
            } else if k.eq_ignore_ascii_case("www-authenticate") {
                auth = Some(v.trim().to_string());
            }
        }
        match (code, location) {
            (200, _) if chunked => return unchunk(&mut r, out, max),
            (200, _) => {
                if length.is_some_and(|l| l > max) {
                    return Err(too_big());
                }
                // Without a length, one byte more than `max` shows that there is more.
                let n = io::copy(&mut r.take(length.unwrap_or(max.saturating_add(1))), out)?;
                return match length {
                    Some(l) if n < l => Err(io::ErrorKind::UnexpectedEof.into()),
                    None if n > max => Err(too_big()),
                    _ => Ok(n),
                };
            }
            (301 | 302 | 303 | 307 | 308, Some(l)) => url = l,
            _ => return Err(io::Error::other(status(code, auth))),
        }
    }
    Err(io::Error::other(format!("{url}: too many redirects")))
}

/// `HTTP <code>`, and what the server asks for.
pub fn status(code: u16, auth: Option<String>) -> String {
    match auth {
        Some(a) if code == 401 => format!("HTTP 401: {a}"),
        _ => format!("HTTP {code}"),
    }
}

/// A chunked body of `max` bytes at most: hex sizes, each chunk, a zero size.
fn unchunk(r: &mut impl BufRead, out: &mut dyn Write, max: u64) -> io::Result<u64> {
    let mut total = 0;
    let mut l = String::new();
    loop {
        line(r, &mut l)?;
        let hex = l.split(';').next().unwrap_or("").trim();
        let n = u64::from_str_radix(hex, 16).map_err(|_| io::Error::other(format!("chunk size {hex:?}")))?;
        if n == 0 {
            return Ok(total);
        }
        if n > max - total {
            return Err(too_big());
        }
        let got = io::copy(&mut r.take(n), out)?;
        if got < n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        total += n;
        line(r, &mut l)?;
    }
}

/// A list of entries or the like: 1 MiB at most, within 30 s.
pub fn text(url: &str) -> io::Result<String> {
    let mut b = vec![];
    get(url, &mut b, 1 << 20, Duration::from_secs(30), &[])?;
    String::from_utf8(b).map_err(io::Error::other)
}

/// `url` to the file `to`, which is in memory: `max` bytes at most, within half an hour.
pub fn file(url: &str, to: &Path, max: u64, headers: &[String]) -> io::Result<u64> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    let mut out = io::BufWriter::new(File::create(to)?);
    get(url, &mut out, max, Duration::from_secs(1800), headers).and_then(|n| out.flush().map(|_| n)).inspect_err(|_| {
        let _ = fs::remove_file(to);
    })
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

    /// The URL of a server that answers its connections with `answers`, in order.
    fn serve(answers: Vec<String>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for (s, a) in l.incoming().zip(answers) {
                let mut s = s.unwrap();
                let mut req = vec![];
                let mut b = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let n = s.read(&mut b).unwrap();
                    req.extend(&b[..n]);
                }
                let _ = s.write_all(a.as_bytes());
            }
        });
        url
    }

    #[test]
    fn redirect_then_chunked_body() {
        let url = serve(vec![
            "HTTP/1.0 302 Found\r\nLocation: /b\r\n\r\n".into(),
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nbo\r\n2;x=y\r\ndy\r\n0\r\n\r\n".into(),
        ]);
        assert_eq!(text(&url).unwrap(), "body");
    }

    #[test]
    fn headers_and_status() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for (n, s) in l.incoming().enumerate() {
                let mut s = s.unwrap();
                let mut req = vec![];
                let mut b = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let k = s.read(&mut b).unwrap();
                    req.extend(&b[..k]);
                }
                let a = if n == 0 {
                    let r = String::from_utf8(req).unwrap();
                    let accept = r.lines().find(|l| l.starts_with("Accept:")).unwrap_or("none").to_string();
                    format!("HTTP/1.0 200 OK\r\n\r\n{accept}")
                } else {
                    "HTTP/1.0 401 No\r\nWWW-Authenticate: Bearer realm=\"https://r/token\"\r\n\r\n".into()
                };
                let _ = s.write_all(a.as_bytes());
            }
        });
        let mut b = vec![];
        get(&url, &mut b, 100, Duration::from_secs(5), &["Accept: a/b".into()]).unwrap();
        assert_eq!(b, b"Accept: a/b");
        let e = get(&url, &mut vec![], 100, Duration::from_secs(5), &[]).unwrap_err();
        assert_eq!(e.to_string(), r#"HTTP 401: Bearer realm="https://r/token""#);
    }

    #[test]
    fn bounds() {
        let ok = "HTTP/1.0 200 OK\r\n";
        let url = serve(vec![
            format!("{ok}\r\nbody"),
            format!("{ok}\r\nbody"),
            format!("{ok}Content-Length: 2\r\n\r\nbody"),
            format!("{ok}Content-Length: 9\r\n\r\nbody"),
            format!("{ok}Content-Length: 5\r\n\r\nbody"),
            format!("{ok}Transfer-Encoding: chunked\r\n\r\n2\r\nbo\r\n2\r\ndy\r\n0\r\n\r\n"),
            format!("{ok}X: {}\r\n\r\nbody", "x".repeat(LINE as usize)),
            format!("{ok}{}\r\nbody", "X: y\r\n".repeat(HEADERS + 1)),
        ]);
        let get = |max| {
            let mut b = vec![];
            get(&url, &mut b, max, Duration::from_secs(5), &[])
                .map(|_| String::from_utf8(b).unwrap())
                .map_err(|e| e.to_string())
        };
        assert_eq!(get(4).unwrap(), "body");
        assert_eq!(get(3).unwrap_err(), "too big");
        assert_eq!(get(4).unwrap(), "bo", "no more than Content-Length");
        assert!(get(9).is_err(), "less than Content-Length");
        assert_eq!(get(4).unwrap_err(), "too big", "Content-Length");
        assert_eq!(get(3).unwrap_err(), "too big", "chunks");
        assert_eq!(get(4).unwrap_err(), "a line too long");
        assert!(get(4).unwrap_err().ends_with("too many headers"));
        // A server that says nothing.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        assert!(super::get(&url, &mut vec![], 4, Duration::from_millis(50), &[]).is_err());
    }
}
