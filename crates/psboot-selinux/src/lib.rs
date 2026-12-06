//! SELinux file labels from a policy's own file_contexts, found as libselinux's file backend (label_file.c) finds
//! them: what setfiles, restorecon or bootc set on a tree.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

mod regex;

/// The xattr labels are in.
pub const XATTR: &str = "security.selinux";

/// The kinds of file a spec may be for (its second field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Any,
    Dir,
    Chr,
    Blk,
    Sock,
    Fifo,
    Lnk,
    Reg,
}

impl Kind {
    /// The kind of a file of `mode` (st_mode, its type bits).
    pub fn of(mode: u32) -> Kind {
        match mode & 0o170000 {
            0o040000 => Kind::Dir,
            0o020000 => Kind::Chr,
            0o060000 => Kind::Blk,
            0o140000 => Kind::Sock,
            0o010000 => Kind::Fifo,
            0o120000 => Kind::Lnk,
            0o100000 => Kind::Reg,
            _ => Kind::Any,
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "--" => Kind::Reg,
            "-d" => Kind::Dir,
            "-c" => Kind::Chr,
            "-b" => Kind::Blk,
            "-s" => Kind::Sock,
            "-p" => Kind::Fifo,
            "-l" => Kind::Lnk,
            _ => return None,
        })
    }

    fn fits(self, k: Kind) -> bool {
        self == Kind::Any || k == Kind::Any || self == k
    }
}

/// A policy's specs, then the ones made for its users, then the machine's own: later ones win.
const FILES: [&str; 3] = ["file_contexts", "file_contexts.homedirs", "file_contexts.local"];
/// libselinux's SPEC_NODE_MAX_DEPTH: specs are kept by up to that many leading path components.
const DEPTH: usize = 3;
/// `<<none>>`: the file is left as it is.
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Spec {
    context: u32,
    kind: Kind,
    /// Which file, which line: the greater wins among regular expressions.
    order: (u8, u32),
}

#[derive(Default)]
struct Node {
    stem: Vec<u8>,
    /// By stem.
    children: Vec<Node>,
    /// Paths without regular expression characters, sorted; the later line first among equal ones.
    literals: Vec<(Vec<u8>, Spec)>,
    /// In the files' order.
    regexes: Vec<(regex::Regex, Spec)>,
}

impl Node {
    fn child(&mut self, stem: Vec<u8>) -> &mut Node {
        let i = match self.children.binary_search_by(|c| c.stem.cmp(&stem)) {
            Ok(i) => i,
            Err(i) => {
                self.children.insert(i, Node { stem, ..Default::default() });
                i
            }
        };
        &mut self.children[i]
    }
}

/// A path substitution: `src`'s path components named as `dst`'s.
struct Sub {
    src: Vec<u8>,
    dst: Vec<u8>,
    /// Up to the first `*` component.
    plen: usize,
    wild: bool,
}

impl Sub {
    /// How much of `p` it replaces.
    fn matches(&self, p: &[u8]) -> Option<usize> {
        if !p.starts_with(&self.src[..self.plen]) {
            return None;
        }
        if !self.wild {
            return matches!(p.get(self.src.len()), None | Some(b'/')).then_some(self.src.len());
        }
        let (pat, mut i, mut j, mut trailing) = (&self.src, self.plen, self.plen, false);
        while j < pat.len() {
            if pat[j] == b'*' && (j == 0 || pat[j - 1] == b'/') && matches!(pat.get(j + 1), None | Some(b'/')) {
                if matches!(p.get(i), None | Some(b'/')) {
                    return None;
                }
                while p.get(i).is_some_and(|&c| c != b'/') {
                    i += 1;
                }
                trailing = j + 1 == pat.len();
                j += 1;
            } else if p.get(i) == Some(&pat[j]) {
                trailing = false;
                i += 1;
                j += 1;
            } else {
                return None;
            }
        }
        let ok = if trailing { p.get(i) == Some(&b'/') } else { matches!(p.get(i), None | Some(b'/')) };
        ok.then_some(i)
    }
}

/// The first of `subs` that fits `p`, applied.
fn sub(subs: &[Sub], p: &[u8]) -> Option<Vec<u8>> {
    let s = subs.iter().find_map(|s| Some((s, s.matches(p)?)))?;
    let (s, mut n) = s;
    if p.get(n) == Some(&b'/') && s.dst == b"/" {
        n += 1;
    }
    Some([&s.dst[..], &p[n..]].concat())
}

/// A substitutions file: its lines `<alias> <path>`, the last line first.
fn subs(text: &str) -> Result<Vec<Sub>, String> {
    let mut out = vec![];
    for l in text.lines() {
        let mut w = l.split_whitespace();
        let (Some(src), Some(dst)) = (w.next(), w.next()) else { continue };
        if src.starts_with('#') {
            continue;
        }
        let b = src.as_bytes();
        let stars: Vec<usize> = (0..b.len()).filter(|&j| b[j] == b'*').collect();
        if stars.iter().any(|&j| (j > 0 && b[j - 1] != b'/') || !matches!(b.get(j + 1), None | Some(b'/'))) {
            return Err(format!("{src}: a * that is not a whole path component"));
        }
        let plen = stars.first().copied().unwrap_or(b.len());
        out.push(Sub { src: b.to_vec(), dst: dst.as_bytes().to_vec(), plen, wild: !stars.is_empty() });
    }
    out.reverse();
    Ok(out)
}

/// The regular expression characters, `\` among them unless it escapes one of libselinux's list.
fn meta(re: &[u8]) -> bool {
    let mut i = 0;
    while i < re.len() {
        match re[i] {
            b'.' | b'^' | b'$' | b'?' | b'*' | b'+' | b'|' | b'[' | b'(' | b'{' | b']' | b')' | b'}' => return true,
            b'\\' => {
                i += 1;
                if !re.get(i).is_some_and(|c| b".^$?*+|[({])}-_,".contains(c)) {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// `re` as a plain path, when it holds no regular expression character.
fn literal(re: &[u8]) -> Option<Vec<u8>> {
    if meta(re) {
        return None;
    }
    let mut out = vec![];
    let mut i = 0;
    while i < re.len() {
        if re[i] == b'\\' {
            i += 1;
        }
        out.push(re[i]);
        i += 1;
    }
    Some(out)
}

/// A file's labels, by path.
pub struct Labels {
    root: Node,
    contexts: Vec<String>,
    /// file_contexts.subs (the machine's), file_contexts.subs_dist (the policy's).
    subs: Vec<Sub>,
    dist: Vec<Sub>,
    cache: RefCell<regex::Cache>,
}

impl Labels {
    /// From the texts of file_contexts, its .homedirs and .local (None where there is none), .subs_dist and .subs.
    pub fn new(files: [Option<&str>; 3], subs_dist: &str, local_subs: &str) -> Result<Labels, String> {
        let mut l = Labels {
            root: Node::default(),
            contexts: vec![],
            subs: subs(local_subs).map_err(|e| format!("file_contexts.subs: {e}"))?,
            dist: subs(subs_dist).map_err(|e| format!("file_contexts.subs_dist: {e}"))?,
            cache: Default::default(),
        };
        let mut known = BTreeMap::new();
        for (input, text) in files.iter().enumerate() {
            let Some(text) = text else { continue };
            for (line, t) in text.lines().enumerate() {
                l.add(t, &mut known, (input as u8, line as u32 + 1))
                    .map_err(|e| format!("{}: line {}: {e}", FILES[input], line + 1))?;
            }
        }
        Ok(l)
    }

    fn add(&mut self, line: &str, known: &mut BTreeMap<String, u32>, order: (u8, u32)) -> Result<(), String> {
        let t = line.trim_start();
        if t.is_empty() || t.starts_with('#') {
            return Ok(());
        }
        let w: Vec<&str> = t.split_whitespace().take(3).collect();
        let (re, kind, context) = match w[..] {
            [re, context] => (re, Kind::Any, context),
            [re, kind, context] => (re, Kind::parse(kind).ok_or_else(|| format!("{kind}: not a file type"))?, context),
            _ => return Err("a field is missing".into()),
        };
        let context = match context {
            "<<none>>" => NONE,
            c => *known.entry(c.to_string()).or_insert_with(|| {
                self.contexts.push(c.to_string());
                self.contexts.len() as u32 - 1
            }),
        };
        let spec = Spec { context, kind, order };
        let mut node = &mut self.root;
        let mut depth = 0;
        match literal(re.as_bytes()) {
            Some(path) => {
                let mut p = &path[..];
                while depth < DEPTH && p.first() == Some(&b'/') {
                    let Some(q) = p[1..].iter().position(|&c| c == b'/') else { break };
                    if q > 0 {
                        node = node.child(p[1..1 + q].to_vec());
                        depth += 1;
                    }
                    p = &p[1 + q..];
                }
                // Before the equal ones: they came earlier.
                let at = node.literals.partition_point(|l| l.0 < path);
                node.literals.insert(at, (path, spec));
            }
            None => {
                let r = regex::Regex::new(re).map_err(|e| format!("{re}: {e}"))?;
                let mut p = re.as_bytes();
                while depth < DEPTH && !p.is_empty() {
                    let Some(q) = p[1..].iter().position(|&c| c == b'/') else { break };
                    if q > 0 {
                        let Some(stem) = literal(&p[1..1 + q]) else { break };
                        node = node.child(stem);
                        depth += 1;
                    }
                    p = &p[1 + q..];
                }
                node.regexes.push((r, spec));
            }
        }
        Ok(())
    }

    /// The context setfiles would give `path` (absolute), a file of `kind`; None to leave it as it is.
    pub fn lookup(&self, path: &str, kind: Kind) -> Option<&str> {
        let mut key = Vec::with_capacity(path.len());
        for &c in path.as_bytes() {
            if !(c == b'/' && key.last() == Some(&b'/')) {
                key.push(c);
            }
        }
        if key.len() > 1 && key.last() == Some(&b'/') {
            key.pop();
        }
        if key.is_empty() {
            return None;
        }
        let key = match sub(&self.subs, &key) {
            Some(k) => sub(&self.dist, &k).unwrap_or(k),
            None => sub(&self.dist, &key).unwrap_or(key),
        };
        // The nodes of the path's leading components, as deep as there are.
        let mut chain = vec![&self.root];
        let mut p = &key[..];
        while p.first() == Some(&b'/') {
            let Some(q) = p[1..].iter().position(|&c| c == b'/') else { break };
            let n = chain[chain.len() - 1];
            match n.children.binary_search_by(|c| c.stem.as_slice().cmp(&p[1..1 + q])) {
                Ok(i) => chain.push(&n.children[i]),
                Err(_) => break,
            }
            p = &p[1 + q..];
        }
        let lits = &chain[chain.len() - 1].literals;
        let first = lits.partition_point(|l| l.0 < key);
        if let Some(s) = lits[first..].iter().take_while(|l| l.0 == key).find(|l| l.1.kind.fits(kind)) {
            return self.context(&s.1);
        }
        let cache = &mut *self.cache.borrow_mut();
        let mut best: Option<&Spec> = None;
        for n in chain.iter().rev() {
            for (r, s) in n.regexes.iter().rev() {
                if best.is_some_and(|b| s.order < b.order) {
                    break;
                }
                if s.kind.fits(kind) && r.matches(&key, cache) {
                    if s.context == NONE {
                        return None;
                    }
                    best = Some(s);
                    break;
                }
            }
        }
        self.context(best?)
    }

    fn context(&self, s: &Spec) -> Option<&str> {
        self.contexts.get(s.context as usize).map(String::as_str)
    }
}

/// An image's SELinux: /etc/selinux/config's mode and type, and that type's labels.
pub struct Policy {
    /// enforcing, permissive or disabled.
    pub mode: String,
    pub name: String,
    pub labels: Labels,
}

/// The policy of the tree `read` reads files of (a path without its leading `/`): None when it has no
/// /etc/selinux/config; why there are no labels if its policy has none to give.
pub fn policy(read: &mut dyn FnMut(&str) -> Option<Vec<u8>>) -> Result<Option<Policy>, String> {
    let Some(config) = read("etc/selinux/config") else { return Ok(None) };
    let config = String::from_utf8_lossy(&config);
    let value = |key: &str| {
        config.lines().find_map(|l| {
            let (k, v) = l.trim().split_once('=')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim().trim_matches('"').to_string())
        })
    };
    let mode = value("SELINUX").unwrap_or_default().to_ascii_lowercase();
    let name = value("SELINUXTYPE").unwrap_or_else(|| "targeted".into());
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return Err(format!("/etc/selinux/config: {name:?} is not a policy's name"));
    }
    let dir = format!("etc/selinux/{name}/contexts/files");
    let mut text = |f: &str| read(&format!("{dir}/{f}")).map(|t| String::from_utf8_lossy(&t).into_owned());
    let Some(base) = text(FILES[0]) else { return Err(format!("no /{dir}/{} in the image", FILES[0])) };
    let (homedirs, local) = (text(FILES[1]), text(FILES[2]));
    let (subs_dist, subs) = (text("file_contexts.subs_dist"), text("file_contexts.subs"));
    let files = [Some(base.as_str()), homedirs.as_deref(), local.as_deref()];
    let labels = Labels::new(files, subs_dist.as_deref().unwrap_or(""), subs.as_deref().unwrap_or(""))
        .map_err(|e| format!("/{dir}/{e}"))?;
    Ok(Some(Policy { mode, name, labels }))
}

/// The files of a policy [`policy`] reads, under the root, for any policy name.
pub fn wanted(path: &str) -> bool {
    path == "etc/selinux/config"
        || path.strip_prefix("etc/selinux/").and_then(|p| p.split_once("/contexts/files/")).is_some_and(|(n, f)| {
            !n.contains('/') && (FILES.contains(&f) || f == "file_contexts.subs_dist" || f == "file_contexts.subs")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(p: &str) -> Option<Vec<u8>> {
        let f = p.strip_prefix("etc/selinux/test/contexts/files/")?;
        std::fs::read(format!("{}/testdata/{f}", env!("CARGO_MANIFEST_DIR"))).ok()
    }

    fn labels() -> Labels {
        let config = b"# comment\nSELINUX=Enforcing\nSELINUXTYPE= \"test\"\n";
        let p = policy(&mut |p| if p == "etc/selinux/config" { Some(config.to_vec()) } else { read(p) });
        let p = p.unwrap().unwrap();
        assert_eq!((p.mode.as_str(), p.name.as_str()), ("enforcing", "test"));
        p.labels
    }

    fn t(l: &Labels, path: &str, kind: Kind) -> Option<String> {
        l.lookup(path, kind).map(|c| c.split(':').nth(2).unwrap().to_string())
    }

    #[test]
    fn last_match_wins() {
        let l = labels();
        let is = |path: &str, kind: Kind, want: Option<&str>| assert_eq!(t(&l, path, kind).as_deref(), want, "{path}");
        is("/", Kind::Dir, Some("root_t"));
        is("/opt", Kind::Dir, Some("default_t"));
        is("/usr/share/x", Kind::Reg, Some("usr_t"));
        is("/usr/bin", Kind::Dir, Some("bin_t"));
        // An exact path before any regular expression, even a later one.
        is("/usr/bin/ls", Kind::Reg, Some("ls_exec_t"));
        is("/usr/bin/lx", Kind::Reg, Some("l_exec_t"));
        // A spec for another kind of file does not count.
        is("/usr/bin/ls", Kind::Dir, Some("bin_t"));
        is("/usr/bin/lx", Kind::Lnk, Some("bin_t"));
        is("/usr/bin/lx", Kind::Any, Some("l_exec_t"));
        // A later line of a shallower node wins over a deeper node's match.
        is("/usr/bin/tool", Kind::Reg, Some("tool_exec_t"));
        is("/sbin/tool", Kind::Reg, Some("tool_exec_t"));
        is("/usr/lib/systemd/systemd", Kind::Reg, Some("init_exec_t"));
        is("/usr/lib/x/deep/y", Kind::Reg, Some("deep_t"));
        is("/usr/lib/x/y/deep", Kind::Reg, Some("usr_t"));
        is("/a/b/c/d/e", Kind::Reg, Some("deep_file_t"));
        is("/a/b/c/d/f", Kind::Reg, Some("default_t"));
        is("/etc/shadow-", Kind::Reg, Some("shadow_t"));
        is("/etc/shadow", Kind::Dir, Some("etc_t"));
        is("/etc/passwd+", Kind::Reg, Some("passwd_file_t"));
        is("/etc/passwd/", Kind::Reg, Some("passwd_file_t"));
        is("//etc//passwd", Kind::Reg, Some("passwd_file_t"));
        is("/etc/passwd2", Kind::Reg, Some("etc_t"));
        is("/etc/foo.conf", Kind::Reg, Some("foo_conf_t"));
        is("/etc/fooxconf", Kind::Reg, Some("etc_t"));
        is("/etc/systemd/system/getty@.service.d/psboot.conf", Kind::Reg, Some("systemd_unit_file_t"));
        // <<none>>: left as it is.
        is("/.journal", Kind::Reg, None);
        is("/proc", Kind::Dir, None);
        is("/proc/1/stat", Kind::Reg, None);
        is("/dev", Kind::Dir, Some("device_t"));
        is("/dev/null", Kind::Chr, Some("null_device_t"));
        is("/dev/null", Kind::Reg, None);
        is("", Kind::Reg, None);
    }

    #[test]
    fn files_in_order() {
        let l = labels();
        let is = |path: &str, kind: Kind, want: &str| assert_eq!(t(&l, path, kind).as_deref(), Some(want), "{path}");
        // homedirs over file_contexts, local over both.
        is("/home", Kind::Dir, "home_root_t");
        is("/home/me", Kind::Dir, "user_home_dir_t");
        is("/home/me", Kind::Reg, "home_root_t");
        is("/home/me/.profile", Kind::Reg, "user_home_t");
        is("/home/me/x", Kind::Reg, "local_t");
        is("/etc/hosts", Kind::Reg, "local_hosts_t");
        // Substitutions: whole components, the machine's first, then the policy's.
        is("/var/run", Kind::Dir, "var_run_t");
        is("/var/run/x.pid", Kind::Reg, "var_run_t");
        is("/var/running", Kind::Reg, "default_t");
        is("/srv/web/index.html", Kind::Reg, "www_t");
        is("/srv/webby", Kind::Reg, "default_t");
        is("/var/lib/x/home/me", Kind::Dir, "user_home_dir_t");
        is("/var/lib/x/home", Kind::Dir, "home_root_t");
        is("/var/lib/home", Kind::Dir, "default_t");
        let none = Labels::new([Some("/etc(/.*)? a:b:etc_t:s0"), None, None], "", "").unwrap();
        assert_eq!(none.lookup("/etc/x", Kind::Reg), Some("a:b:etc_t:s0"));
        assert_eq!(none.lookup("/usr", Kind::Dir), None);
    }

    #[test]
    fn refused() {
        let bad = |fc: &str| Labels::new([Some(fc), None, None], "", "").err().unwrap();
        assert_eq!(bad("/a"), "file_contexts: line 1: a field is missing");
        assert_eq!(bad("\n/a -x t"), "file_contexts: line 2: -x: not a file type");
        assert!(bad("/a( t").starts_with("file_contexts: line 1: /a(: "));
        assert!(Labels::new([Some(""), None, None], "", "/a*b /c").is_err());
        assert!(policy(&mut |_| None).unwrap().is_none());
        let e = policy(&mut |p| (p == "etc/selinux/config").then(|| b"SELINUX=permissive\n".to_vec())).err();
        assert_eq!(e.unwrap(), "no /etc/selinux/targeted/contexts/files/file_contexts in the image");
        assert!(wanted("etc/selinux/config") && wanted("etc/selinux/targeted/contexts/files/file_contexts.local"));
        assert!(!wanted("etc/selinux/targeted/contexts/files/file_contexts.bin"));
        assert!(!wanted("etc/selinux/a/b/contexts/files/file_contexts"));
    }
}
