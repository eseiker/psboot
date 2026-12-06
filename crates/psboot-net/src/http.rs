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

/// `http://host[:port]/path?query` as host, port and request target.
fn parse(url: &str) -> io::Result<(String, u16, String)> {
    let (host, port, rest) = crate::split(url, "http", 80)?;
    let rest = rest.split('#').next().unwrap_or_default();
    Ok((host, port, if rest.is_empty() { "/".into() } else { target(rest)? }))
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

/// "Name: value", a token for its name and no control characters in its value.
fn header(h: &str) -> bool {
    h.split_once(':').is_some_and(|(k, v)| {
        !k.is_empty()
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            && !v.chars().any(|c| c.is_control() && c != '\t')
    })
}

/// A URL reference's scheme, authority, path, query and fragment (RFC 3986, appendix B).
type Parts<'a> = (Option<&'a str>, Option<&'a str>, &'a str, Option<&'a str>, Option<&'a str>);

fn parts(s: &str) -> Parts<'_> {
    let (s, fragment) = s.split_once('#').map_or((s, None), |(s, f)| (s, Some(f)));
    let (s, query) = s.split_once('?').map_or((s, None), |(s, q)| (s, Some(q)));
    let (scheme, s) = match s.find([':', '/']) {
        Some(i) if i > 0 && s.as_bytes()[i] == b':' => (Some(&s[..i]), &s[i + 1..]),
        _ => (None, s),
    };
    let (authority, path) = match s.strip_prefix("//") {
        Some(r) => {
            let (a, p) = r.split_at(r.find('/').unwrap_or(r.len()));
            (Some(a), p)
        }
        None => (None, s),
    };
    (scheme, authority, path, query, fragment)
}

/// RFC 3986's remove_dot_segments.
fn dots(path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let mut segments = path.split('/').peekable();
    while let Some(s) = segments.next() {
        let last = segments.peek().is_none();
        match s {
            "." | ".." => {
                // The first of an absolute path's is the root, which stays.
                if s == ".." && out.len() > 1 {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

/// `rel` resolved against `base` (RFC 3986, 5.2).
pub fn join(base: &str, rel: &str) -> String {
    let (b, r) = (parts(base), parts(rel));
    let (scheme, authority, path, query) = if r.0.is_some() {
        (r.0, r.1, dots(r.2), r.3)
    } else if r.1.is_some() {
        (b.0, r.1, dots(r.2), r.3)
    } else if r.2.is_empty() {
        (b.0, b.1, b.2.to_string(), r.3.or(b.3))
    } else if r.2.starts_with('/') {
        (b.0, b.1, dots(r.2), r.3)
    } else if b.1.is_some() && b.2.is_empty() {
        (b.0, b.1, dots(&format!("/{}", r.2)), r.3)
    } else {
        let dir = &b.2[..b.2.rfind('/').map_or(0, |i| i + 1)];
        (b.0, b.1, dots(&format!("{dir}{}", r.2)), r.3)
    };
    let mut s = String::new();
    for (pre, part, post) in [("", scheme, ":"), ("//", authority, "")] {
        if let Some(p) = part {
            s += &format!("{pre}{p}{post}");
        }
    }
    s += &path;
    for (pre, part) in [("?", query), ("#", r.4)] {
        if let Some(p) = part {
            s += &format!("{pre}{p}");
        }
    }
    s
}

/// The body of `url`, `max` bytes at most, written to `out` within `wait`; up to three redirects are followed.
/// `headers` ("Name: value") go to the first host and port only. An answer other than 200 is the error
/// `HTTP <code>`, with `: <WWW-Authenticate>` on a 401.
pub fn get(url: &str, out: &mut dyn Write, max: u64, wait: Duration, headers: &[String]) -> io::Result<u64> {
    if !headers.iter().all(|h| header(h)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a header that is not one"));
    }
    let mut url = url.to_string();
    let end = Instant::now() + wait;
    let (first, first_port, _) = parse(url.as_str())?;
    for _ in 0..4 {
        let (host, port, path) = parse(&url)?;
        let ip = crate::dns::resolve(&host)?;
        let left = end.saturating_duration_since(Instant::now());
        let connect = left.clamp(Duration::from_millis(1), Duration::from_secs(10));
        let mut s = TcpStream::connect_timeout(&(ip, port).into(), connect)?;
        let authority = if port == 80 { host.clone() } else { format!("{host}:{port}") };
        let mut ask = format!("GET {path} HTTP/1.0\r\nHost: {authority}\r\nUser-Agent: psboot\r\n");
        for h in headers.iter().filter(|_| (&host, port) == (&first, first_port)) {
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
fn status(code: u16, auth: Option<String>) -> String {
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
        assert_eq!(parse("http://h/a b?q=é#f").unwrap().2, "/a%20b?q=%C3%A9");
        assert_eq!(parse("http://h?x").unwrap(), ("h".into(), 80, "?x".into()));
        assert!(parse("http://h/a\r\nX: y").is_err());
        assert!(parse("http://u@h/").is_err());
        assert!(header("Accept: a/b") && !header("Accept: a\r\nX: y") && !header("A b: c") && !header("x"));
    }

    #[test]
    fn references() {
        // RFC 3986, 5.4.
        let base = "http://a/b/c/d;p?q";
        for (rel, want) in [
            ("g:h", "g:h"),
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("g;x=1/../y", "http://a/b/c/y"),
        ] {
            assert_eq!(join(base, rel), want, "{rel}");
        }
        assert_eq!(join("tftp://10.0.2.2/pxe/a.cfg", "b/c"), "tftp://10.0.2.2/pxe/b/c");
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
