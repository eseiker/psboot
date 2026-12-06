//! file_contexts' regular expressions as libselinux has PCRE2 match them: on bytes, the whole path (`^(?:..)$`),
//! `.` any byte. Run as a Pike VM: time linear in the path whatever the pattern, no backtracking.
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Bytes, a bit each.
type Set = [u64; 4];

/// Groups nested deeper are refused, as programs bigger and, as in PCRE2, counts over REPEAT.
const DEPTH: u32 = 64;
const SIZE: usize = 1 << 16;
const REPEAT: u32 = 65535;

enum Ast {
    Byte(u8),
    Set(Box<Set>),
    Start,
    End,
    Cat(Vec<Ast>),
    Alt(Vec<Ast>),
    Rep(Box<Ast>, u32, Option<u32>),
}

impl Ast {
    /// Whether no instruction comes of it.
    fn nothing(&self) -> bool {
        match self {
            Ast::Cat(v) => v.iter().all(Ast::nothing),
            Ast::Rep(x, ..) => x.nothing(),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Inst {
    Byte(u8),
    Set(u32),
    Split(u32, u32),
    Jmp(u32),
    Start,
    End,
    Match,
}

pub struct Regex {
    prog: Vec<Inst>,
    sets: Vec<Set>,
    /// The bytes every match starts with; the program matches what follows them.
    prefix: Vec<u8>,
}

/// What matching needs, kept between matches.
#[derive(Default)]
pub struct Cache {
    cur: Threads,
    next: Threads,
    stack: Vec<u32>,
}

#[derive(Default)]
struct Threads {
    dense: Vec<u32>,
    sparse: Vec<u32>,
    len: usize,
}

impl Threads {
    fn fit(&mut self, n: usize) {
        if self.sparse.len() < n {
            self.dense.resize(n, 0);
            self.sparse.resize(n, 0);
        }
        self.len = 0;
    }

    fn has(&self, pc: u32) -> bool {
        let i = self.sparse[pc as usize] as usize;
        i < self.len && self.dense[i] == pc
    }

    fn add(&mut self, pc: u32) {
        self.dense[self.len] = pc;
        self.sparse[pc as usize] = self.len as u32;
        self.len += 1;
    }
}

fn has(s: &Set, b: u8) -> bool {
    s[(b >> 6) as usize] & (1 << (b & 63)) != 0
}

fn put(s: &mut Set, b: u8) {
    s[(b >> 6) as usize] |= 1 << (b & 63);
}

fn of(f: impl Fn(u8) -> bool) -> Set {
    let mut s = [0; 4];
    (0..=255).filter(|&b| f(b)).for_each(|b| put(&mut s, b));
    s
}

fn not(s: Set) -> Set {
    s.map(|w| !w)
}

/// `\d`, `\w`, `\s` and their complements.
fn perl(c: u8) -> Option<Set> {
    let s = match c.to_ascii_lowercase() {
        b'd' => of(|b| b.is_ascii_digit()),
        b'w' => of(|b| b.is_ascii_alphanumeric() || b == b'_'),
        b's' => of(|b| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')),
        _ => return None,
    };
    Some(if c.is_ascii_uppercase() { not(s) } else { s })
}

fn posix(name: &[u8]) -> Option<Set> {
    Some(match name {
        b"alpha" => of(|b| b.is_ascii_alphabetic()),
        b"digit" => of(|b| b.is_ascii_digit()),
        b"alnum" => of(|b| b.is_ascii_alphanumeric()),
        b"upper" => of(|b| b.is_ascii_uppercase()),
        b"lower" => of(|b| b.is_ascii_lowercase()),
        b"space" => of(|b| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')),
        b"xdigit" => of(|b| b.is_ascii_hexdigit()),
        b"punct" => of(|b| b.is_ascii_punctuation()),
        b"word" => of(|b| b.is_ascii_alphanumeric() || b == b'_'),
        _ => return None,
    })
}

/// A byte `\c` stands for, out of a class or in one: letters and digits other than these are refused.
fn escaped(c: u8) -> Result<u8, String> {
    Ok(match c {
        b'n' => b'\n',
        b't' => b'\t',
        b'r' => b'\r',
        b'f' => 0x0c,
        b'e' => 0x1b,
        b'a' => 0x07,
        c if c.is_ascii_alphanumeric() => return Err(format!("\\{} is not supported", c as char)),
        c => c,
    })
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: u32,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn next(&mut self) -> Result<u8, String> {
        let c = self.peek().ok_or("ends too early")?;
        self.i += 1;
        Ok(c)
    }

    fn alt(&mut self) -> Result<Ast, String> {
        let mut v = vec![self.cat()?];
        while self.peek() == Some(b'|') {
            self.i += 1;
            v.push(self.cat()?);
        }
        Ok(if v.len() == 1 { v.pop().unwrap() } else { Ast::Alt(v) })
    }

    fn cat(&mut self) -> Result<Ast, String> {
        let mut v = vec![];
        while let Some(c) = self.peek() {
            if c == b'|' || c == b')' {
                break;
            }
            let a = self.atom()?;
            v.push(self.quant(a)?);
        }
        Ok(Ast::Cat(v))
    }

    fn atom(&mut self) -> Result<Ast, String> {
        Ok(match self.next()? {
            b'(' => {
                self.depth += 1;
                if self.depth > DEPTH {
                    return Err("groups nested too deep".into());
                }
                if self.s[self.i..].starts_with(b"?:") {
                    self.i += 2;
                } else if self.peek() == Some(b'?') {
                    return Err("(? is not supported but as (?:".into());
                }
                let a = self.alt()?;
                if self.next()? != b')' {
                    return Err("a ( without )".into());
                }
                self.depth -= 1;
                a
            }
            b'[' => self.class()?,
            b'.' => Ast::Set(Box::new([!0; 4])),
            b'^' => Ast::Start,
            b'$' => Ast::End,
            b'\\' => {
                let c = self.next()?;
                match perl(c) {
                    Some(s) => Ast::Set(Box::new(s)),
                    None => Ast::Byte(escaped(c)?),
                }
            }
            b'*' | b'+' | b'?' => return Err("nothing to repeat".into()),
            b'{' if self.counted(self.i - 1).is_some() => return Err("nothing to repeat".into()),
            c => Ast::Byte(c),
        })
    }

    /// `{n}`, `{n,}`, `{n,m}` at `at`: (n, m, its length). Anything else there is a `{`. A count too big for a
    /// u32 is u32::MAX.
    fn counted(&self, at: usize) -> Option<(u32, Option<u32>, usize)> {
        let s = &self.s[at + 1..];
        let num = |s: &[u8]| -> (Option<u32>, usize) {
            let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
            let v = s[..n].iter().fold(0u32, |v, c| v.saturating_mul(10).saturating_add((c - b'0') as u32));
            ((n > 0).then_some(v), n)
        };
        let (min, a) = num(s);
        let min = min?;
        match s.get(a)? {
            b'}' => Some((min, Some(min), a + 2)),
            b',' => {
                let (max, b) = num(&s[a + 1..]);
                (s.get(a + 1 + b)? == &b'}' && max.is_none_or(|m| m >= min)).then_some((min, max, a + b + 3))
            }
            _ => None,
        }
    }

    fn quant(&mut self, a: Ast) -> Result<Ast, String> {
        let (min, max) = match self.peek() {
            Some(b'*') => (0, None),
            Some(b'+') => (1, None),
            Some(b'?') => (0, Some(1)),
            Some(b'{') => match self.counted(self.i) {
                Some((n, m, _)) if n.max(m.unwrap_or(0)) > REPEAT => return Err("a count over 65535".into()),
                Some((n, m, len)) => {
                    self.i += len - 1;
                    (n, m)
                }
                None => return Ok(a),
            },
            _ => return Ok(a),
        };
        self.i += 1;
        match self.peek() {
            // Lazy: the same paths match.
            Some(b'?') => self.i += 1,
            Some(b'+') => return Err("possessive quantifiers are not supported".into()),
            _ => {}
        }
        if matches!(self.peek(), Some(b'*' | b'+' | b'?'))
            || self.peek() == Some(b'{') && self.counted(self.i).is_some()
        {
            return Err("nothing to repeat".into());
        }
        Ok(Ast::Rep(Box::new(a), min, max))
    }

    fn class(&mut self) -> Result<Ast, String> {
        let mut s = [0; 4];
        let neg = self.peek() == Some(b'^');
        if neg {
            self.i += 1;
        }
        let mut first = true;
        loop {
            let c = self.next().map_err(|_| "a [ without ]")?;
            if c == b']' && !first {
                break;
            }
            first = false;
            if c == b'[' && self.peek() == Some(b':') {
                let rest = &self.s[self.i + 1..];
                let end = rest.windows(2).position(|w| w == b":]").ok_or("a [: without :]")?;
                let (inv, name) = match rest[..end].strip_prefix(b"^") {
                    Some(n) => (true, n),
                    None => (false, &rest[..end]),
                };
                let p = posix(name).ok_or("an unknown [:class:]")?;
                let p = if inv { not(p) } else { p };
                (0..4).for_each(|k| s[k] |= p[k]);
                self.i += end + 3;
                continue;
            }
            let lo = if c == b'\\' {
                let e = self.next()?;
                if let Some(p) = perl(e) {
                    (0..4).for_each(|k| s[k] |= p[k]);
                    continue;
                }
                escaped(e)?
            } else {
                c
            };
            if self.peek() == Some(b'-') && self.s.get(self.i + 1).is_some_and(|&c| c != b']') {
                self.i += 1;
                let hi = match self.next()? {
                    b'\\' => escaped(self.next()?)?,
                    b'[' if self.peek() == Some(b':') => return Err("a range to a [:class:]".into()),
                    h => h,
                };
                if hi < lo {
                    return Err("a range out of order".into());
                }
                (lo..=hi).for_each(|b| put(&mut s, b));
            } else {
                put(&mut s, lo);
            }
        }
        Ok(Ast::Set(Box::new(if neg { not(s) } else { s })))
    }
}

struct Prog {
    prog: Vec<Inst>,
    sets: Vec<Set>,
}

impl Prog {
    fn push(&mut self, i: Inst) -> Result<u32, String> {
        if self.prog.len() >= SIZE {
            return Err("too big".into());
        }
        self.prog.push(i);
        Ok(self.prog.len() as u32 - 1)
    }

    fn here(&self) -> u32 {
        self.prog.len() as u32
    }

    fn emit(&mut self, a: &Ast) -> Result<(), String> {
        match a {
            Ast::Byte(b) => drop(self.push(Inst::Byte(*b))?),
            Ast::Set(s) => {
                self.sets.push(**s);
                self.push(Inst::Set(self.sets.len() as u32 - 1))?;
            }
            Ast::Start => drop(self.push(Inst::Start)?),
            Ast::End => drop(self.push(Inst::End)?),
            Ast::Cat(v) => v.iter().try_for_each(|x| self.emit(x))?,
            Ast::Alt(v) => {
                let mut ends = vec![];
                for (k, x) in v.iter().enumerate() {
                    if k + 1 == v.len() {
                        self.emit(x)?;
                        break;
                    }
                    let split = self.push(Inst::Split(0, 0))?;
                    self.emit(x)?;
                    ends.push(self.push(Inst::Jmp(0))?);
                    self.prog[split as usize] = Inst::Split(split + 1, self.here());
                }
                let end = self.here();
                ends.iter().for_each(|&j| self.prog[j as usize] = Inst::Jmp(end));
            }
            Ast::Rep(x, min, max) => {
                // An empty group is the same any number of times.
                if x.nothing() {
                    return Ok(());
                }
                for _ in 0..*min {
                    self.emit(x)?;
                }
                match max {
                    None => {
                        let split = self.push(Inst::Split(0, 0))?;
                        self.emit(x)?;
                        self.push(Inst::Jmp(split))?;
                        self.prog[split as usize] = Inst::Split(split + 1, self.here());
                    }
                    Some(max) => {
                        let mut splits = vec![];
                        for _ in *min..*max {
                            splits.push(self.push(Inst::Split(0, 0))?);
                            self.emit(x)?;
                        }
                        let end = self.here();
                        splits.iter().for_each(|&s| self.prog[s as usize] = Inst::Split(s + 1, end));
                    }
                }
            }
        }
        Ok(())
    }
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let mut p = Parser { s: pattern.as_bytes(), i: 0, depth: 0 };
        let mut ast = p.alt()?;
        if p.i < p.s.len() {
            return Err("a ) without (".into());
        }
        let mut prefix = vec![];
        if let Ast::Cat(v) = &mut ast {
            let n = v.iter().take_while(|a| matches!(a, Ast::Byte(_))).count();
            prefix = v.drain(..n).map(|a| if let Ast::Byte(b) = a { b } else { 0 }).collect();
        }
        let mut prog = Prog { prog: vec![], sets: vec![] };
        prog.emit(&ast)?;
        prog.push(Inst::Match)?;
        Ok(Regex { prog: prog.prog, sets: prog.sets, prefix })
    }

    /// Whether the whole of `s` matches.
    pub fn matches(&self, s: &[u8], c: &mut Cache) -> bool {
        let Some(s) = s.strip_prefix(&self.prefix[..]) else { return false };
        // Where `s` starts in the path, for `^`.
        let off = self.prefix.len();
        let n = self.prog.len();
        c.cur.fit(n);
        c.next.fit(n);
        self.add(&mut c.cur, &mut c.stack, 0, off, s.len());
        for (i, &b) in s.iter().enumerate() {
            if c.cur.len == 0 {
                return false;
            }
            c.next.len = 0;
            for k in 0..c.cur.len {
                let pc = c.cur.dense[k];
                let on = match self.prog[pc as usize] {
                    Inst::Byte(x) => x == b,
                    Inst::Set(n) => has(&self.sets[n as usize], b),
                    _ => false,
                };
                if on {
                    self.add(&mut c.next, &mut c.stack, pc + 1, off + i + 1, s.len() - i - 1);
                }
            }
            core::mem::swap(&mut c.cur, &mut c.next);
        }
        c.cur.dense[..c.cur.len].iter().any(|&pc| self.prog[pc as usize] == Inst::Match)
    }

    /// `pc` and what it reaches without a byte, at `at` with `left` bytes to go.
    fn add(&self, t: &mut Threads, stack: &mut Vec<u32>, pc: u32, at: usize, left: usize) {
        stack.push(pc);
        while let Some(pc) = stack.pop() {
            if t.has(pc) {
                continue;
            }
            t.add(pc);
            match self.prog[pc as usize] {
                Inst::Jmp(to) => stack.push(to),
                Inst::Split(a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                Inst::Start if at == 0 => stack.push(pc + 1),
                Inst::End if left == 0 => stack.push(pc + 1),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(re: &str, s: &str) -> bool {
        Regex::new(re).unwrap().matches(s.as_bytes(), &mut Cache::default())
    }

    #[test]
    fn whole_paths() {
        assert!(m("/usr/bin(/.*)?", "/usr/bin") && m("/usr/bin(/.*)?", "/usr/bin/ls"));
        assert!(!m("/usr/bin(/.*)?", "/usr/bin2") && !m("/usr/bin(/.*)?", "/usr/bi") && !m("/usr", "/usr/"));
        assert!(
            m("/dev/tty[0-9]*", "/dev/tty") && m("/dev/tty[0-9]*", "/dev/tty12") && !m("/dev/tty[0-9]*", "/dev/ttyS0")
        );
        assert!(m("/home/[^/]+", "/home/me") && !m("/home/[^/]+", "/home/me/x") && !m("/home/[^/]+", "/home/"));
        assert!(
            m("/(usr/)?s?bin/x", "/bin/x") && m("/(usr/)?s?bin/x", "/usr/sbin/x") && !m("/(usr/)?s?bin/x", "/usr/x")
        );
        assert!(m("/a/(b|cd|)e", "/a/be") && m("/a/(b|cd|)e", "/a/cde") && m("/a/(b|cd|)e", "/a/e"));
        assert!(m("/a\\.b", "/a.b") && !m("/a\\.b", "/axb") && m("/a.b", "/axb") && m("/a.b", "/a\nb"));
        assert!(m("/x[-\\+]y", "/x+y") && m("/x[-\\+]y", "/x-y") && !m("/x[-\\+]y", "/x\\y"));
        assert!(m("/[a-ep-z]", "/q") && !m("/[a-ep-z]", "/k") && m("/[]a]", "/]") && m("/[^]a]", "/b"));
        assert!(m("/v{2}", "/vv") && !m("/v{2}", "/v") && m("/v{1,2}x", "/vvx") && !m("/v{1,2}x", "/vvvx"));
        assert!(m("/v{2,}", "/vvvvv") && !m("/v{2,}", "/v") && m("/a{", "/a{") && m("/a{x}", "/a{x}"));
        assert!(m("/[[:digit:]]+\\d\\w", "/12_") && !m("/[[:digit:]]+", "/1a") && m("/a\\-b_", "/a-b_"));
        assert!(m("(/.*)?", "") && m("/.*", "/") && m("^/a$", "/a") && !m("/a^", "/a") && m("/a*?", "/aaa"));
        assert!(m("(?:/a)+", "/a/a") && m("((a*)*)*b", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"));
    }

    #[test]
    fn refused() {
        for bad in ["/a(", "/a)", "*a", "/a**", "/a++", "/[a", "/(?=a)", "/\\q", "/[z-a]", "/[[:nope:]]", "/a\\"] {
            assert!(Regex::new(bad).is_err(), "{bad}");
        }
        assert!(Regex::new(&"(".repeat(100)).is_err());
        assert!(Regex::new("(((a{1000}){1000}){1000})").is_err());
        assert!(Regex::new("/a{65536}").is_err() && Regex::new("/a{1,4000000000}").is_err());
        assert!(Regex::new("/a{99999999999999999999}").is_err());
        assert!(m("/a(){65535}b", "/ab") && m("/((){65535}){65535}x{2}", "/xx") && m("/a{0,1000}", "/aaa"));
    }
}
