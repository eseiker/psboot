//! What psboot and its plugins that fetch share: URL references resolved as RFC 3986 has it, for every scheme, and
//! the head of an HTTP response.
#![no_std]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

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

/// Whether `h` is a request header "Name: value": a token for its name and no control characters in its value.
pub fn is_header(h: &str) -> bool {
    h.split_once(':').is_some_and(|(k, v)| {
        !k.is_empty()
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            && !v.chars().any(|c| c.is_control() && c != '\t')
    })
}

/// What an HTTP response's status line and headers say of how to read it.
#[derive(Debug, Default, PartialEq)]
pub struct Head {
    pub code: u16,
    /// Content-Length.
    pub length: Option<u64>,
    /// Transfer-Encoding ends in chunked.
    pub chunked: bool,
    pub location: Option<String>,
    /// WWW-Authenticate.
    pub authenticate: Option<String>,
}

impl Head {
    pub fn new(status_line: &str) -> Result<Head, &'static str> {
        let mut words = status_line.split_whitespace();
        let http = words.next().is_some_and(|v| v.starts_with("HTTP/"));
        let code = words.next().filter(|_| http).and_then(|c| c.parse().ok()).ok_or("not HTTP")?;
        Ok(Head { code, ..Default::default() })
    }

    /// Takes a header line in.
    pub fn header(&mut self, line: &str) -> Result<(), &'static str> {
        let Some((k, v)) = line.split_once(':') else { return Ok(()) };
        let v = v.trim();
        match k.to_ascii_lowercase().as_str() {
            "content-length" => self.length = Some(v.parse().map_err(|_| "a bad Content-Length")?),
            "transfer-encoding" => {
                self.chunked = v.rsplit(',').next().is_some_and(|c| c.trim().eq_ignore_ascii_case("chunked"))
            }
            "location" => self.location = Some(v.into()),
            "www-authenticate" => self.authenticate = Some(v.into()),
            _ => {}
        }
        Ok(())
    }

    /// Where it redirects a GET of `url` to.
    pub fn redirect(&self, url: &str) -> Option<String> {
        let to = self.location.as_ref().filter(|_| matches!(self.code, 301 | 302 | 303 | 307 | 308))?;
        Some(join(url, to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads() {
        let head = |lines: &[&str]| {
            let mut h = Head::new(lines[0])?;
            lines[1..].iter().try_for_each(|l| h.header(l)).map(|_| h)
        };
        let h = head(&["HTTP/1.1 401 Unauthorized\r\n", "WWW-Authenticate: Bearer realm=\"https://r/t\"\r\n"]).unwrap();
        assert_eq!((h.code, h.authenticate.as_deref()), (401, Some("Bearer realm=\"https://r/t\"")));
        let h = head(&["HTTP/1.1 200 OK", "content-length:7", "Transfer-Encoding: gzip, Chunked", "X"]).unwrap();
        assert_eq!((h.length, h.chunked, h.redirect("http://a/b")), (Some(7), true, None));
        assert!(!head(&["HTTP/1.1 200 OK", "Transfer-Encoding: chunked, gzip"]).unwrap().chunked);
        let h = head(&["HTTP/1.0 302 Found", "Location: ../c?d"]).unwrap();
        assert_eq!(h.redirect("http://a/b/e/f").as_deref(), Some("http://a/b/c?d"));
        assert_eq!(head(&["HTTP/1.1 304 Not Modified", "Location: /c"]).unwrap().redirect("http://a/b"), None);
        assert_eq!(head(&["HTTP/1.1 301 Moved"]).unwrap().redirect("http://a/b"), None);
        assert_eq!(head(&["HTTP/1.1 200 OK", "Content-Length: 1x"]), Err("a bad Content-Length"));
        for not in ["", "220 smtp ready", "SSH-2.0-x 200", "HTTP/1.1 OK"] {
            assert_eq!(head(&[not]), Err("not HTTP"), "{not}");
        }
    }

    #[test]
    fn headers() {
        assert!(is_header("Accept: a/b") && !is_header("Accept: a\r\nX: y") && !is_header("A b: c") && !is_header("x"));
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
}
