//! Flattened DeviceTrees (the DTB format): read into a tree, changed, written back.
use std::io;

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;
/// How deep nodes may nest, as Linux unflattens them (FDT_MAX_DEPTH): writing and dropping a tree recurse.
const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub props: Vec<(String, Vec<u8>)>,
    pub children: Vec<Node>,
}

/// A tree with its memory reservations.
#[derive(Clone, Debug, PartialEq)]
pub struct Fdt {
    pub reserved: Vec<(u64, u64)>,
    pub boot_cpu: u32,
    pub root: Node,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a DeviceTree: {what}"))
}

fn be32(b: &[u8], at: usize) -> io::Result<u32> {
    Ok(u32::from_be_bytes(b.get(at..at + 4).ok_or_else(|| bad("short"))?.try_into().unwrap()))
}

fn be64(b: &[u8], at: usize) -> io::Result<u64> {
    Ok(u64::from_be_bytes(b.get(at..at + 8).ok_or_else(|| bad("short"))?.try_into().unwrap()))
}

/// A NUL-terminated string at `at`.
fn cstr(b: &[u8], at: usize) -> io::Result<&str> {
    let s = b.get(at..).ok_or_else(|| bad("a name past its end"))?;
    let s = &s[..s.iter().position(|&c| c == 0).ok_or_else(|| bad("a name without its end"))?];
    std::str::from_utf8(s).map_err(|_| bad("a name that is not text"))
}

impl Fdt {
    pub fn read(b: &[u8]) -> io::Result<Fdt> {
        if be32(b, 0)? != MAGIC {
            return Err(bad("no magic"));
        }
        let size = (be32(b, 4)? as usize).min(b.len());
        let b = &b[..size];
        let (structs, strings, rsv) = (be32(b, 8)? as usize, be32(b, 12)? as usize, be32(b, 16)? as usize);
        if be32(b, 24)? > 17 || be32(b, 20)? < 16 {
            return Err(bad("a version psboot does not know"));
        }
        let mut reserved = vec![];
        for at in (rsv..).step_by(16) {
            match (be64(b, at)?, be64(b, at + 8)?) {
                (_, 0) => break,
                r => reserved.push(r),
            }
        }
        let mut at = structs;
        let mut stack: Vec<Node> = vec![];
        loop {
            let token = be32(b, at)?;
            at += 4;
            match token {
                BEGIN_NODE => {
                    let name = cstr(b, at)?.to_string();
                    at = (at + name.len() + 1).next_multiple_of(4);
                    if stack.len() == MAX_DEPTH {
                        return Err(bad("nodes nested too deep"));
                    }
                    stack.push(Node { name, ..Node::default() });
                }
                END_NODE => {
                    let n = stack.pop().ok_or_else(|| bad("a node ended twice"))?;
                    match stack.last_mut() {
                        Some(parent) => parent.children.push(n),
                        None => {
                            let boot_cpu = be32(b, 28)?;
                            return Ok(Fdt { reserved, boot_cpu, root: n });
                        }
                    }
                }
                PROP => {
                    let (len, name) = (be32(b, at)? as usize, be32(b, at + 4)? as usize);
                    let value = b.get(at + 8..at + 8 + len).ok_or_else(|| bad("a property past its end"))?;
                    let name = cstr(b, strings + name)?.to_string();
                    stack.last_mut().ok_or_else(|| bad("a property outside nodes"))?.props.push((name, value.into()));
                    at = (at + 8 + len).next_multiple_of(4);
                }
                NOP => {}
                END => return Err(bad("no root node")),
                _ => return Err(bad("an unknown token")),
            }
        }
    }

    pub fn write(&self) -> Vec<u8> {
        let (mut structs, mut strings) = (vec![], vec![]);
        node(&self.root, &mut structs, &mut strings);
        structs.extend(END.to_be_bytes());
        let rsv = 40;
        let at_structs = rsv + (self.reserved.len() + 1) * 16;
        let at_strings = at_structs + structs.len();
        let size = (at_strings + strings.len()).next_multiple_of(8);
        let mut b = Vec::with_capacity(size);
        for v in [MAGIC, size as u32, at_structs as u32, at_strings as u32, rsv as u32, 17, 16, self.boot_cpu] {
            b.extend(v.to_be_bytes());
        }
        b.extend((strings.len() as u32).to_be_bytes());
        b.extend((structs.len() as u32).to_be_bytes());
        for &(a, n) in self.reserved.iter().chain([&(0, 0)]) {
            b.extend(a.to_be_bytes());
            b.extend(n.to_be_bytes());
        }
        b.extend(structs);
        b.extend(strings);
        b.resize(size, 0);
        b
    }
}

fn node(n: &Node, out: &mut Vec<u8>, strings: &mut Vec<u8>) {
    out.extend(BEGIN_NODE.to_be_bytes());
    out.extend(n.name.as_bytes());
    out.push(0);
    out.resize(out.len().next_multiple_of(4), 0);
    for (name, value) in &n.props {
        let at = find(strings, name).unwrap_or_else(|| {
            let at = strings.len();
            strings.extend(name.as_bytes());
            strings.push(0);
            at
        });
        out.extend(PROP.to_be_bytes());
        out.extend((value.len() as u32).to_be_bytes());
        out.extend((at as u32).to_be_bytes());
        out.extend(value);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    for c in &n.children {
        node(c, out, strings);
    }
    out.extend(END_NODE.to_be_bytes());
}

/// Where `name` is in the strings block already.
fn find(strings: &[u8], name: &str) -> Option<usize> {
    let mut at = 0;
    for s in strings.split(|&c| c == 0) {
        if s == name.as_bytes() {
            return Some(at);
        }
        at += s.len() + 1;
    }
    None
}

impl Node {
    pub fn prop(&self, name: &str) -> Option<&[u8]> {
        self.props.iter().find(|(n, _)| n == name).map(|(_, v)| &v[..])
    }

    pub fn set(&mut self, name: &str, value: impl Into<Vec<u8>>) {
        let value = value.into();
        match self.props.iter_mut().find(|(n, _)| n == name) {
            Some(p) => p.1 = value,
            None => self.props.push((name.into(), value)),
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.props.retain(|(n, _)| n != name);
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    /// The child `name`, made when there is none.
    pub fn child_mut(&mut self, name: &str) -> &mut Node {
        match self.children.iter().position(|c| c.name == name) {
            Some(i) => &mut self.children[i],
            None => {
                self.children.push(Node { name: name.into(), ..Node::default() });
                self.children.last_mut().unwrap()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut t = Fdt { reserved: vec![(0x1000, 0x2000)], boot_cpu: 0, root: Node::default() };
        t.root.set("model", b"psboot\0".to_vec());
        t.root.set("#address-cells", 2u32.to_be_bytes().to_vec());
        let chosen = t.root.child_mut("chosen");
        chosen.set("bootargs", b"quiet\0".to_vec());
        chosen.set("linux,initrd-start", 5u64.to_be_bytes().to_vec());
        t.root.child_mut("memory@40000000").set("device_type", b"memory\0".to_vec());
        let b = t.write();
        assert_eq!(b.len() % 8, 0);
        let back = Fdt::read(&b).unwrap();
        assert_eq!(back, t);
        assert_eq!(back.root.child("chosen").unwrap().prop("bootargs"), Some(&b"quiet\0"[..]));
        assert!(Fdt::read(&b[..20]).is_err());
        // Nested as deep as Linux takes, and one deeper.
        let nested = |depth: usize| {
            let mut root = Node::default();
            for _ in 1..depth {
                root = Node { name: "n".into(), children: vec![root], ..Node::default() };
            }
            Fdt { reserved: vec![], boot_cpu: 0, root }.write()
        };
        assert!(Fdt::read(&nested(MAX_DEPTH)).is_ok() && Fdt::read(&nested(MAX_DEPTH + 1)).is_err());
    }
}
