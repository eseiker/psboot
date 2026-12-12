//! HTTP/1.0 GET. Servers should answer it without chunks; some chunk anyway.
//! A server is not trusted with psboot's memory or time: lines, headers, bodies and the whole answer have bounds.

use crate::http1::{self, Error};
pub use psboot_url::join;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// The connection until `end`: no read waits past it, or longer than 30 s.
struct Timed {
    stream: TcpStream,
    end: Instant,
}

impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left.min(Duration::from_secs(30))))?;
        self.stream.read(b)
    }
}

impl http1::Conn for BufReader<Timed> {
    type Error = io::Error;

    fn send(&mut self, data: &[u8]) -> io::Result<()> {
        self.get_mut().stream.write_all(data)
    }

    fn fill(&mut self) -> io::Result<&[u8]> {
        // As std's readers do, a read a signal interrupted is tried again.
        while let Err(e) = self.fill_buf() {
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        self.fill_buf()
    }

    fn consume(&mut self, n: usize) {
        BufRead::consume(self, n);
    }
}

/// http:// until `end`.
struct Http {
    end: Instant,
}

impl http1::Scheme for Http {
    type Error = io::Error;
    type Conn = BufReader<Timed>;
    const NAME: &str = "http";
    const PORT: u16 = 80;
    const VERSION: &str = "HTTP/1.0";

    fn parse(&self, url: &str) -> io::Result<(String, u16, String)> {
        parse(url)
    }

    fn connect(&mut self, host: &str, port: u16) -> io::Result<BufReader<Timed>> {
        let ip = crate::dns::resolve(host)?;
        let left = self.end.saturating_duration_since(Instant::now());
        let connect = left.clamp(Duration::from_millis(1), Duration::from_secs(10));
        let stream = TcpStream::connect_timeout(&(ip, port).into(), connect)?;
        Ok(BufReader::new(Timed { stream, end: self.end }))
    }
}

/// `http://host[:port]/path?query` as host, port and request target.
fn parse(url: &str) -> io::Result<(String, u16, String)> {
    let (host, port, rest) = crate::split(url, "http", 80)?;
    let rest = rest.split('#').next().unwrap_or_default();
    Ok((host, port, if rest.starts_with('/') { target(rest)? } else { format!("/{}", target(rest)?) }))
}

/// Percent-encodes what a request target may not hold as it is; a control character is an error.
fn target(s: &str) -> io::Result<String> {
    let mut t = String::new();
    for c in s.chars() {
        if c.is_control() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a control character in the URL"));
        }
        if c.is_ascii_graphic() && !"\"<>\\^`{|}".contains(c) {
            t.push(c);
        } else {
            c.encode_utf8(&mut [0; 4]).bytes().for_each(|b| t += &format!("%{b:02X}"));
        }
    }
    Ok(t)
}

/// The body of `url`, `max` bytes at most, written to `out` within `wait`; up to three redirects are followed.
/// `headers` ("Name: value") go to the first host and port only. An answer other than 200 is the error [`Status`].
fn get(url: &str, out: &mut dyn Write, max: u64, wait: Duration, headers: &[String]) -> io::Result<u64> {
    let mut http = Http { end: Instant::now() + wait };
    http1::get(&mut http, url, headers, max, &mut |b| out.write_all(b)).map_err(error)
}

fn error(e: Error<io::Error>) -> io::Error {
    match e {
        Error::Scheme(e) => e,
        Error::Status { code, authenticate } => io::Error::other(Status { code, authenticate }),
        Error::Early => io::ErrorKind::UnexpectedEof.into(),
        Error::Redirected(url) => io::Error::new(io::ErrorKind::InvalidInput, format!("{url}: only http://")),
        Error::Header => io::Error::new(io::ErrorKind::InvalidInput, e.to_string()),
        Error::NotUtf8 => io::Error::new(io::ErrorKind::InvalidData, e.to_string()),
        e => io::Error::other(e.to_string()),
    }
}

/// A server's answer that is no success, inside the error of [`file`] and [`text`].
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub code: u16,
    /// Its WWW-Authenticate header.
    pub authenticate: Option<String>,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "HTTP {}", self.code)
    }
}

impl std::error::Error for Status {}

/// The status in `e`, when a server's answer is why.
pub fn status(e: &io::Error) -> Option<&Status> {
    e.get_ref()?.downcast_ref()
}

/// A list of entries or the like: 1 MiB at most, within 30 s.
pub fn text(url: &str) -> io::Result<String> {
    let mut b = vec![];
    get(url, &mut b, crate::TEXT_MAX, crate::TEXT_WAIT, &[])?;
    String::from_utf8(b).map_err(io::Error::other)
}

/// `url` to the file `to`, which is in memory: `max` bytes at most, within half an hour.
pub fn file(url: &str, to: &Path, max: u64, headers: &[String]) -> io::Result<u64> {
    crate::save(to, |out| get(url, out, max, crate::FILE_WAIT, headers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http1::{HEADERS, LINE};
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
        assert_eq!(parse("http://h/a b?q=é#f").unwrap().2, "/a%20b?q=%C3%A9");
        assert_eq!(parse("http://h?x").unwrap(), ("h".into(), 80, "/?x".into()));
        assert_eq!(parse("http://h#f").unwrap().2, "/");
        assert!(parse("http://h/a\r\nX: y").is_err());
        assert!(parse("http://u@h/").is_err());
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
                    let line = |h: &str| r.lines().find(|l| l.starts_with(h)).unwrap_or("none").to_string();
                    format!("HTTP/1.0 200 OK\r\n\r\n{}\n{}", line("Accept:"), line("Host:"))
                } else {
                    "HTTP/1.0 401 No\r\nWWW-Authenticate: Bearer realm=\"https://r/token\"\r\n\r\n".into()
                };
                let _ = s.write_all(a.as_bytes());
            }
        });
        let mut b = vec![];
        get(&url, &mut b, 100, Duration::from_secs(5), &["Accept: a/b".into()]).unwrap();
        let authority = &url["http://".len()..url.len() - "/a".len()];
        assert_eq!(String::from_utf8(b).unwrap(), format!("Accept: a/b\nHost: {authority}"));
        assert!(get(&url, &mut vec![], 100, Duration::from_secs(5), &["A: b\r\nC: d".into()]).is_err());
        let e = get(&url, &mut vec![], 100, Duration::from_secs(5), &[]).unwrap_err();
        let s = Status { code: 401, authenticate: Some(r#"Bearer realm="https://r/token""#.into()) };
        assert_eq!((status(&e), e.to_string().as_str()), (Some(&s), "HTTP 401"));
        assert_eq!(status(&io::Error::other("HTTP 401")), None);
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
            format!("{ok}X: {}\r\n\r\nbody", "x".repeat(LINE)),
            format!("{ok}{}\r\nbody", "X: y\r\n".repeat(HEADERS + 1)),
            "220 ready\r\n\r\nbody".into(),
            format!("{ok}Content-Length: 4x\r\n\r\nbody"),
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
        assert_eq!(get(4).unwrap_err(), "not HTTP");
        assert_eq!(get(4).unwrap_err(), "a bad Content-Length");
        // A server that says nothing.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        assert!(super::get(&url, &mut vec![], 4, Duration::from_millis(50), &[]).is_err());
    }
}
