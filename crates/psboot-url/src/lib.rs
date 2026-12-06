//! URL references resolved as RFC 3986 has it, for every scheme psboot and its plugins fetch.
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

#[cfg(test)]
mod tests {
    use super::*;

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
