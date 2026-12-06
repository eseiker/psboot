//! Just enough JSON for what a payload hands over in memory and what psboot keeps: connection.json,
//! `{"devices": [{"peer": .., "key": ..}], ..}`, and the like; and what plugins say.
#![no_std]
extern crate alloc;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    pub fn parse(s: &str) -> Option<Json> {
        let mut p = Parser(s.trim().as_bytes(), 0);
        let v = p.value(DEPTH)?;
        p.ws();
        (p.1 == p.0.len()).then_some(v)
    }

    pub fn get(&self, k: &str) -> Option<&Json> {
        match self {
            Json::Obj(m) => m.get(k),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn str(&self, k: &str) -> Option<&str> {
        self.get(k)?.as_str()
    }

    pub fn num(&self, k: &str) -> Option<f64> {
        match self.get(k)? {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    /// The list under `k`, or none.
    pub fn list(&self, k: &str) -> &[Json] {
        match self.get(k) {
            Some(Json::List(l)) => l,
            _ => &[],
        }
    }

    /// The object under `k`: its keys sorted, not as written, each with its value (the last, for a key twice).
    pub fn obj(&self, k: &str) -> Option<&BTreeMap<String, Json>> {
        match self.get(k)? {
            Json::Obj(m) => Some(m),
            _ => None,
        }
    }
}

/// `s` as a JSON string.
pub fn quote(s: &str) -> String {
    let mut o = String::from('"');
    for c in s.chars() {
        match c {
            '"' => o += "\\\"",
            '\\' => o += "\\\\",
            c if (c as u32) < 0x20 => o += &format!("\\u{:04x}", c as u32),
            c => o.push(c),
        }
    }
    o + "\""
}

/// Lists and objects nest this deep: the parser recurses, and its input can be anyone's.
const DEPTH: usize = 64;

struct Parser<'a>(&'a [u8], usize);

impl Parser<'_> {
    fn ws(&mut self) {
        while self.0.get(self.1).is_some_and(u8::is_ascii_whitespace) {
            self.1 += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        self.ws();
        let ok = self.0.get(self.1) == Some(&b);
        self.1 += ok as usize;
        ok
    }

    fn word(&mut self, w: &str, v: Json) -> Option<Json> {
        self.0[self.1..].starts_with(w.as_bytes()).then(|| self.1 += w.len())?;
        Some(v)
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        self.ws();
        match *self.0.get(self.1)? {
            b'{' => {
                self.1 += 1;
                let mut m = BTreeMap::new();
                if self.eat(b'}') {
                    return Some(Json::Obj(m));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.eat(b':').then_some(())?;
                    m.insert(k, self.value(depth.checked_sub(1)?)?);
                    if self.eat(b'}') {
                        return Some(Json::Obj(m));
                    }
                    self.eat(b',').then_some(())?;
                }
            }
            b'[' => {
                self.1 += 1;
                let mut l = vec![];
                if self.eat(b']') {
                    return Some(Json::List(l));
                }
                loop {
                    l.push(self.value(depth.checked_sub(1)?)?);
                    if self.eat(b']') {
                        return Some(Json::List(l));
                    }
                    self.eat(b',').then_some(())?;
                }
            }
            b'"' => self.string().map(Json::Str),
            b't' => self.word("true", Json::Bool(true)),
            b'f' => self.word("false", Json::Bool(false)),
            b'n' => self.word("null", Json::Null),
            _ => {
                let n = self.0[self.1..].iter().take_while(|b| b"+-.eE0123456789".contains(b)).count();
                let t = core::str::from_utf8(&self.0[self.1..self.1 + n]).ok()?;
                let v: f64 = t.parse().ok()?;
                // One past what a float holds is no number: it would be an infinity, or a 0 that was not written.
                let digits = t.bytes().take_while(|b| !b"eE".contains(b)).any(|b| (b'1'..=b'9').contains(&b));
                (v.is_finite() && (v != 0.0) == digits).then_some(())?;
                self.1 += n;
                Some(Json::Num(v))
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        (self.0.get(self.1) == Some(&b'"')).then_some(())?;
        self.1 += 1;
        let mut out = vec![];
        loop {
            let b = *self.0.get(self.1)?;
            self.1 += 1;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let e = *self.0.get(self.1)?;
                    self.1 += 1;
                    let c = match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let hex = |p: &mut Self| {
                                let h = core::str::from_utf8(p.0.get(p.1..p.1 + 4)?).ok()?;
                                p.1 += 4;
                                u32::from_str_radix(h, 16).ok()
                            };
                            let mut u = hex(self)?;
                            // A surrogate pair.
                            if (0xd800..0xdc00).contains(&u) && self.0[self.1..].starts_with(b"\\u") {
                                self.1 += 2;
                                u = 0x10000 + ((u - 0xd800) << 10) + hex(self)?.checked_sub(0xdc00)?;
                            }
                            char::from_u32(u)?
                        }
                        e => e as char,
                    };
                    out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
                b => out.push(b),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let j = Json::parse(
            r#"{"version":2,"adapter":null,"devices":[{"peer":"A0:5A:5E:01:02:03","type":4,"ok":true}],
                "networks":[{"ssid":"Café \"5G\"","psk":"a\\b"}], "n": -1.5e1}"#,
        )
        .unwrap();
        assert_eq!(j.num("version"), Some(2.0));
        assert_eq!(j.get("adapter"), Some(&Json::Null));
        assert_eq!(j.list("devices")[0].str("peer"), Some("A0:5A:5E:01:02:03"));
        let n = &j.list("networks")[0];
        assert_eq!((n.str("ssid"), n.str("psk")), (Some("Café \"5G\""), Some("a\\b")));
        assert_eq!(j.num("n"), Some(-15.0));
        assert!(j.list("none").is_empty());
        let slots = Json::parse(r#"{"slots": {"10": "c", "2": "d", "1": "b", "0": {}, "1": "a"}, "n": 1}"#).unwrap();
        let got: Vec<_> = slots.obj("slots").unwrap().iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(got, [("0", None), ("1", Some("a")), ("10", Some("c")), ("2", Some("d"))]);
        assert!(slots.obj("n").is_none() && slots.obj("none").is_none() && Json::Null.obj("slots").is_none());
        assert_eq!(Json::parse(&quote("x\"\\\n")), Some(Json::Str("x\"\\\n".into())));
        assert!(Json::parse("{\"a\":1,}").is_none() && Json::parse("[1] x").is_none());
        assert!(["1e999", "-1e999", "1e-999", "[0.0e0, 5e-999]"].iter().all(|n| Json::parse(n).is_none()));
        assert_eq!(Json::parse("[0, -0.0, 0e999, 5e-324]"), Json::parse("[0, 0, 0, 5e-324]"));
        let deep = |n: usize| Json::parse(&format!("{}1{}", "[".repeat(n), "]".repeat(n)));
        assert!(deep(DEPTH).is_some() && deep(DEPTH + 1).is_none() && deep(50_000).is_none());
        assert!(Json::parse(&"{\"a\":".repeat(50_000)).is_none() && Json::parse(r#""\ud800\u0041""#).is_none());
    }
}
