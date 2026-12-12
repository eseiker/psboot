//! An HTTP/1 GET over any transport: psboot's http:// and the https plugin's. No std, so that plugins link it.
//! A server is not trusted with memory: lines, headers, bodies and redirects have bounds.
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use psboot_url::{Head, is_header};

pub(crate) const LINE: usize = 8192;
pub(crate) const HEADERS: usize = 100;
const REDIRECTS: usize = 3;

/// A connection to a server, read as `BufRead` reads.
pub trait Conn {
    type Error;
    fn send(&mut self, data: &[u8]) -> Result<(), Self::Error>;
    /// What came and is not consumed yet; empty at the connection's end.
    fn fill(&mut self) -> Result<&[u8], Self::Error>;
    fn consume(&mut self, n: usize);
    /// After a body without a length: whether the connection ended where the server meant it to.
    fn whole(&self) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// A URL scheme: its URLs and connections to its servers.
pub trait Scheme {
    type Error;
    type Conn: Conn<Error = Self::Error>;
    const NAME: &str;
    const PORT: u16;
    /// "HTTP/1.0", or "HTTP/1.1", which asks the server to close the connection after its answer.
    const VERSION: &str;
    /// `url` as host, port and request target.
    fn parse(&self, url: &str) -> Result<(String, u16, String), Self::Error>;
    fn connect(&mut self, host: &str, port: u16) -> Result<Self::Conn, Self::Error>;
}

/// Where [`get`] writes a body, a piece at a time.
pub type Out<'a, E> = dyn FnMut(&[u8]) -> Result<(), E> + 'a;

/// Why [`get`] failed.
#[derive(Debug, PartialEq)]
pub enum Error<E> {
    /// The scheme's or its connection's.
    Scheme(E),
    /// A header to send that is not "Name: value".
    Header,
    /// [`Head`]'s.
    Head(&'static str),
    LineTooLong,
    NotUtf8,
    /// The connection ended before the answer did.
    Early,
    /// The URL that answered them.
    TooManyHeaders(String),
    TooManyRedirects(String),
    /// To a URL of another scheme.
    Redirected(String),
    /// An answer other than 200, and its WWW-Authenticate header.
    Status {
        code: u16,
        authenticate: Option<String>,
    },
    TooBig,
    /// A chunk's size that is no number.
    Chunk(String),
}

impl<E: core::fmt::Display> core::fmt::Display for Error<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Error::Scheme(e) => write!(f, "{e}"),
            Error::Header => f.write_str("a header that is not one"),
            Error::Head(e) => f.write_str(e),
            Error::LineTooLong => f.write_str("a line too long"),
            Error::NotUtf8 => f.write_str("a line not UTF-8"),
            Error::Early => f.write_str("the answer ends early"),
            Error::TooManyHeaders(url) => write!(f, "{url}: too many headers"),
            Error::TooManyRedirects(url) => write!(f, "{url}: too many redirects"),
            Error::Redirected(url) => write!(f, "redirected to {url}"),
            Error::Status { code, .. } => write!(f, "HTTP {code}"),
            Error::TooBig => f.write_str("too big"),
            Error::Chunk(size) => write!(f, "chunk size {size:?}"),
        }
    }
}

/// What is wrong with a URL [`split`] refuses.
#[derive(Debug, PartialEq)]
pub enum Bad {
    Scheme,
    Port,
    Host,
}

/// `<scheme>://host[:port]<rest>`: the host, the port (`port` when it names none) and the rest.
pub fn split<'a>(url: &'a str, scheme: &str, port: u16) -> Result<(String, u16, &'a str), Bad> {
    let rest = url.strip_prefix(scheme).and_then(|r| r.strip_prefix("://")).ok_or(Bad::Scheme)?;
    let (authority, rest) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| Bad::Port)?),
        None => (authority, port),
    };
    if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) {
        return Err(Bad::Host);
    }
    Ok((host.to_string(), port, rest))
}

/// The body of `url` to `out`, `max` bytes at most; up to REDIRECTS redirects within the scheme are followed.
/// `headers` ("Name: value") go to the first host and port only.
pub fn get<S: Scheme>(
    scheme: &mut S,
    url: &str,
    headers: &[String],
    max: u64,
    out: &mut Out<'_, S::Error>,
) -> Result<u64, Error<S::Error>> {
    if !headers.iter().all(|h| is_header(h)) {
        return Err(Error::Header);
    }
    let mut url = url.to_string();
    let (first, first_port, _) = scheme.parse(&url).map_err(Error::Scheme)?;
    for _ in 0..=REDIRECTS {
        let (host, port, target) = scheme.parse(&url).map_err(Error::Scheme)?;
        let mut c = scheme.connect(&host, port).map_err(Error::Scheme)?;
        let headers = headers.iter().filter(|_| (&host, port) == (&first, first_port));
        c.send(request::<S>(&host, port, &target, headers).as_bytes()).map_err(Error::Scheme)?;
        let head = head(&mut c, &url)?;
        if let Some(to) = head.redirect(&url) {
            if !to.starts_with(&format!("{}://", S::NAME)) {
                return Err(Error::Redirected(to));
            }
            url = to;
            continue;
        }
        if head.code != 200 {
            return Err(Error::Status { code: head.code, authenticate: head.authenticate });
        }
        return body(&mut c, &head, max, out);
    }
    Err(Error::TooManyRedirects(url))
}

fn request<'a, S: Scheme>(host: &str, port: u16, target: &str, headers: impl Iterator<Item = &'a String>) -> String {
    // RFC 9110, 7.2: the port too when it is not the scheme's.
    let authority = if port == S::PORT { host.to_string() } else { format!("{host}:{port}") };
    let close = if S::VERSION == "HTTP/1.1" { "Connection: close\r\n" } else { "" };
    let mut ask = format!("GET {target} {}\r\nHost: {authority}\r\nUser-Agent: psboot\r\n{close}", S::VERSION);
    for h in headers {
        ask += &format!("{h}\r\n");
    }
    ask + "\r\n"
}

/// The next line, without its end, LINE bytes at most.
fn line<C: Conn>(c: &mut C) -> Result<String, Error<C::Error>> {
    let mut l = Vec::new();
    loop {
        let rest = c.fill().map_err(Error::Scheme)?;
        if rest.is_empty() {
            return Err(Error::Early);
        }
        let end = rest.iter().position(|&b| b == b'\n');
        let n = end.map_or(rest.len(), |i| i + 1);
        l.extend_from_slice(&rest[..n]);
        c.consume(n);
        if l.len() > LINE {
            return Err(Error::LineTooLong);
        }
        if end.is_some() {
            break;
        }
    }
    while l.last().is_some_and(|&b| b == b'\n' || b == b'\r') {
        l.pop();
    }
    String::from_utf8(l).map_err(|_| Error::NotUtf8)
}

/// The status line and headers, up to the empty line.
fn head<C: Conn>(c: &mut C, url: &str) -> Result<Head, Error<C::Error>> {
    let mut head = Head::new(&line(c)?).map_err(Error::Head)?;
    for n in 0..=HEADERS {
        let l = line(c)?;
        if l.is_empty() {
            return Ok(head);
        }
        if n == HEADERS {
            break;
        }
        head.header(&l).map_err(Error::Head)?;
    }
    Err(Error::TooManyHeaders(url.into()))
}

fn body<C: Conn>(c: &mut C, head: &Head, max: u64, out: &mut Out<'_, C::Error>) -> Result<u64, Error<C::Error>> {
    if head.chunked {
        return unchunk(c, max, out);
    }
    if head.length.is_some_and(|l| l > max) {
        return Err(Error::TooBig);
    }
    // Without a length, one byte more than `max` shows that there is more.
    let n = copy(c, head.length.unwrap_or(max.saturating_add(1)), out)?;
    match head.length {
        Some(l) if n < l => Err(Error::Early),
        None if n > max => Err(Error::TooBig),
        None => c.whole().map(|_| n).map_err(Error::Scheme),
        _ => Ok(n),
    }
}

/// `n` bytes to `out`, fewer where the connection ends; how many.
fn copy<C: Conn>(c: &mut C, n: u64, out: &mut Out<'_, C::Error>) -> Result<u64, Error<C::Error>> {
    let mut done = 0;
    while done < n {
        let rest = c.fill().map_err(Error::Scheme)?;
        if rest.is_empty() {
            break;
        }
        let k = rest.len().min(usize::try_from(n - done).unwrap_or(usize::MAX));
        out(&rest[..k]).map_err(Error::Scheme)?;
        c.consume(k);
        done += k as u64;
    }
    Ok(done)
}

/// A chunked body of `max` bytes at most: hex sizes, each chunk, a zero size.
fn unchunk<C: Conn>(c: &mut C, max: u64, out: &mut Out<'_, C::Error>) -> Result<u64, Error<C::Error>> {
    let mut total = 0;
    loop {
        let l = line(c)?;
        let hex = l.split(';').next().unwrap_or_default().trim();
        let n = u64::from_str_radix(hex, 16).map_err(|_| Error::Chunk(hex.into()))?;
        if n == 0 {
            return Ok(total);
        }
        if n > max - total {
            return Err(Error::TooBig);
        }
        if copy(c, n, out)? < n {
            return Err(Error::Early);
        }
        total += n;
        line(c)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A server's answer in memory, brought a few bytes at a time as a network does.
    struct Answer {
        data: &'static [u8],
        at: usize,
    }

    impl Conn for Answer {
        type Error = String;
        fn send(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn fill(&mut self) -> Result<&[u8], String> {
            Ok(&self.data[self.at..self.data.len().min(self.at + 5)])
        }
        fn consume(&mut self, n: usize) {
            self.at += n;
        }
        fn whole(&self) -> Result<(), String> {
            if self.data.ends_with(b"cut") { Err("cut".into()) } else { Ok(()) }
        }
    }

    /// Servers that answer each connection with the next of `answers`; where it connected.
    struct Fake<const V: u8> {
        answers: Vec<&'static [u8]>,
        asked: Vec<String>,
    }

    impl<const V: u8> Scheme for Fake<V> {
        type Error = String;
        type Conn = Answer;
        const NAME: &str = "x";
        const PORT: u16 = 1;
        const VERSION: &str = if V == 0 { "HTTP/1.0" } else { "HTTP/1.1" };
        fn parse(&self, url: &str) -> Result<(String, u16, String), String> {
            let (host, port, rest) = split(url, "x", 1).map_err(|e| format!("{e:?}"))?;
            Ok((host, port, rest.into()))
        }
        fn connect(&mut self, host: &str, port: u16) -> Result<Answer, String> {
            self.asked.push(format!("{host}:{port}"));
            Ok(Answer { data: self.answers.remove(0), at: 0 })
        }
    }

    fn fetch(answers: &[&'static [u8]], max: u64) -> Result<String, Error<String>> {
        let mut f = Fake::<0> { answers: answers.to_vec(), asked: vec![] };
        let mut b = vec![];
        get(&mut f, "x://h/a", &[], max, &mut |d| {
            b.extend_from_slice(d);
            Ok(())
        })?;
        Ok(String::from_utf8(b).unwrap())
    }

    #[test]
    fn urls() {
        assert_eq!(split("x://h:8/a?b#c", "x", 1), Ok(("h".into(), 8, "/a?b#c")));
        assert_eq!(split("x://h#c", "x", 1), Ok(("h".into(), 1, "#c")));
        assert_eq!(split("y://h/", "x", 1), Err(Bad::Scheme));
        assert_eq!(split("x://h:x/", "x", 1), Err(Bad::Port));
        assert_eq!(split("x://u@h/", "x", 1), Err(Bad::Host));
        assert_eq!(split("x:///a", "x", 1), Err(Bad::Host));
    }

    #[test]
    fn requests() {
        let h = ["A: b".to_string()];
        let ask = request::<Fake<0>>("h", 1, "/a", h.iter());
        assert_eq!(ask, "GET /a HTTP/1.0\r\nHost: h\r\nUser-Agent: psboot\r\nA: b\r\n\r\n");
        let ask = request::<Fake<1>>("h", 2, "/", [].iter());
        assert_eq!(ask, "GET / HTTP/1.1\r\nHost: h:2\r\nUser-Agent: psboot\r\nConnection: close\r\n\r\n");
    }

    #[test]
    fn redirects() {
        let moved: &[u8] = b"HTTP/1.0 302 Found\r\nLocation: x://o:2/b\r\n\r\n";
        let mut f = Fake::<0> { answers: vec![moved, b"HTTP/1.0 200 OK\r\n\r\nok"], asked: vec![] };
        assert_eq!(get(&mut f, "x://h/a", &[], 9, &mut |_| Ok(())), Ok(2));
        assert_eq!(f.asked, ["h:1", "o:2"]);
        assert_eq!(fetch(&[moved; 4], 9), Err(Error::TooManyRedirects("x://o:2/b".into())));
        let other: &[u8] = b"HTTP/1.0 301 Moved\r\nLocation: y://h/\r\n\r\n";
        assert_eq!(fetch(&[other], 9), Err(Error::Redirected("y://h/".into())));
    }

    #[test]
    fn bodies() {
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nokcut"], 9), Ok("ok".into()));
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\n\r\nokcut"], 9), Err(Error::Scheme("cut".into())));
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\n\r\n0123456789"], 9), Err(Error::TooBig));
        let chunks: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\nzz\r\n";
        assert_eq!(fetch(&[chunks], 9), Err(Error::Chunk("zz".into())));
    }

    /// Where psboot's http:// and the https plugin did not do the same: the one they share now.
    #[test]
    fn picked() {
        // The connection's end before the empty line is an early end, not the head's.
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\nA: b"], 9), Err(Error::Early));
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\n"], 9), Err(Error::Early));
        assert_eq!(fetch(&[b""], 9), Err(Error::Early));
        // Only an empty line ends the head; one of blanks is a header without a colon.
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\n  \r\n\r\nok"], 9), Ok("ok".into()));
        // A length or a chunk bigger than what is left is too big before any of it comes.
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\nContent-Length: 10\r\n\r\nok"], 9), Err(Error::TooBig));
        let chunks: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\na\r\nok";
        assert_eq!(fetch(&[chunks], 9), Err(Error::TooBig));
        // The connection's end where a chunk's size or its line's end is due is an early end.
        let cut: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n";
        assert_eq!(fetch(&[cut], 9), Err(Error::Early));
        assert_eq!(fetch(&[b"HTTP/1.0 200 OK\r\nA: \xff\r\n\r\n"], 9), Err(Error::NotUtf8));
    }
}
