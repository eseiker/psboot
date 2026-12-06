//! LVM2: logical volumes of linear and striped segments, made read-only
//! from the volume group's text metadata, as `vgchange -ay` would.
use crate::dm;
use psboot_blk::gpt::le;
use psboot_blk::root::{Disks, Sysfs};
use psboot_core::log;
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, PartialEq)]
pub enum V {
    S(String),
    N(i64),
    A(Vec<V>),
    Sec(Vec<(String, V)>),
}

impl V {
    pub fn get(&self, k: &str) -> Option<&V> {
        match self {
            V::Sec(v) => v.iter().find(|(n, _)| n == k).map(|(_, v)| v),
            _ => None,
        }
    }
    fn n(&self, k: &str) -> Option<u64> {
        match self.get(k)? {
            V::N(n) => u64::try_from(*n).ok(),
            _ => None,
        }
    }
    fn s(&self, k: &str) -> Option<&str> {
        match self.get(k)? {
            V::S(s) => Some(s),
            _ => None,
        }
    }
    fn sections(&self) -> impl Iterator<Item = (&String, &V)> {
        let v = match self {
            V::Sec(v) => &v[..],
            _ => &[],
        };
        v.iter().filter(|(_, v)| matches!(v, V::Sec(_))).map(|(n, v)| (n, v))
    }
}

/// LVM's config format: `name = value`, `name { ... }`, values strings,
/// numbers or [lists]; # comments.
pub fn parse(text: &str) -> Option<V> {
    let mut p = Parser { text: text.as_bytes(), at: 0, depth: 32 };
    let v = p.items()?;
    p.ws();
    (p.at == p.text.len()).then_some(V::Sec(v))
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    /// How much deeper sections and lists may nest.
    depth: usize,
}

impl Parser<'_> {
    fn down(&mut self) -> Option<()> {
        self.depth = self.depth.checked_sub(1)?;
        Some(())
    }
    fn ws(&mut self) {
        while let Some(&c) = self.text.get(self.at) {
            if c == b'#' {
                while self.text.get(self.at).is_some_and(|&c| c != b'\n') {
                    self.at += 1;
                }
            } else if c.is_ascii_whitespace() {
                self.at += 1;
            } else {
                break;
            }
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.text.get(self.at).copied()
    }
    fn word(&mut self) -> Option<String> {
        self.ws();
        let s = self.at;
        while self.text.get(self.at).is_some_and(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(c)) {
            self.at += 1;
        }
        (self.at > s).then(|| String::from_utf8_lossy(&self.text[s..self.at]).into_owned())
    }
    fn items(&mut self) -> Option<Vec<(String, V)>> {
        let mut v = vec![];
        while !matches!(self.peek(), None | Some(b'}')) {
            let k = self.word()?;
            match self.peek()? {
                b'{' => {
                    self.at += 1;
                    self.down()?;
                    let inner = self.items()?;
                    self.depth += 1;
                    (self.peek()? == b'}').then(|| self.at += 1)?;
                    v.push((k, V::Sec(inner)));
                }
                b'=' => {
                    self.at += 1;
                    v.push((k, self.value()?));
                }
                _ => return None,
            }
        }
        Some(v)
    }
    fn value(&mut self) -> Option<V> {
        match self.peek()? {
            b'"' => {
                self.at += 1;
                let mut s = vec![];
                loop {
                    match *self.text.get(self.at)? {
                        b'"' => break,
                        b'\\' => {
                            self.at += 1;
                            s.push(*self.text.get(self.at)?);
                        }
                        c => s.push(c),
                    }
                    self.at += 1;
                }
                self.at += 1;
                Some(V::S(String::from_utf8_lossy(&s).into_owned()))
            }
            b'[' => {
                self.at += 1;
                self.down()?;
                let mut a = vec![];
                loop {
                    match self.peek()? {
                        b']' => break,
                        b',' => self.at += 1,
                        _ => a.push(self.value()?),
                    }
                }
                (self.at, self.depth) = (self.at + 1, self.depth + 1);
                Some(V::A(a))
            }
            _ => self.word()?.parse().ok().map(V::N),
        }
    }
}

const LABEL: &[u8] = b"LABELONE";
const MDA_MAGIC: &[u8] = b" LVM2 x[5A%r0N*>";
/// The most metadata text read: LVM's own areas are a MiB.
const METADATA_MAX: u64 = 8 << 20;

/// A physical volume's UUID (without dashes) and its newest metadata text.
pub fn pv(dev: &Path) -> Option<(String, String)> {
    let f = File::open(dev).ok()?;
    let mut head = [0u8; 2048];
    f.read_exact_at(&mut head, 0).ok()?;
    let at =
        (0..4).map(|i| i * 512).find(|&at| &head[at..at + 8] == LABEL && &head[at + 24..at + 32] == b"LVM2 001")?;
    let h = head.get(at + le(&head, at + 20, 4) as usize..).filter(|h| h.len() >= 40)?;
    let uuid = String::from_utf8_lossy(&h[..32]).into_owned();
    // Data areas, then metadata areas: (offset, size) lists ending in zeros.
    let mut lists = vec![vec![]];
    for e in h[40..].chunks_exact(16) {
        let (off, size) = (le(e, 0, 8), le(e, 8, 8));
        if off == 0 {
            if lists.len() == 2 {
                break;
            }
            lists.push(vec![]);
            continue;
        }
        lists.last_mut()?.push((off, size));
    }
    // An area that cannot be read is passed over: LVM keeps a second one for that.
    let texts = lists.get(1)?.iter().filter_map(|&(mda, mda_size)| area(&f, mda, mda_size));
    Some((uuid, texts.max_by_key(|t| t.0)?.1))
}

/// The metadata text in the area at `mda`, and its seqno.
fn area(f: &File, mda: u64, mda_size: u64) -> Option<(u64, String)> {
    let mut m = [0u8; 64];
    f.read_exact_at(&mut m, mda).ok()?;
    let (off, size) = (le(&m, 40, 8), le(&m, 48, 8));
    // Within its area.
    if &m[4..20] != MDA_MAGIC || off < 512 || off >= mda_size || size > mda_size.min(METADATA_MAX) {
        return None;
    }
    let (size, from) = (size as usize, mda.checked_add(off)?);
    let mut text = vec![0u8; size];
    // A ring after the 512-byte header.
    let first = size.min((mda_size - off) as usize);
    f.read_exact_at(&mut text[..first], from).ok()?;
    f.read_exact_at(&mut text[first..], mda.checked_add(512)?).ok()?;
    let text = String::from_utf8_lossy(&text).trim_end_matches('\0').to_string();
    let seqno = parse(&text)?.sections().next()?.1.n("seqno")?;
    Some((seqno, text))
}

/// The device mapper's name for vg/lv.
pub fn dm_name(vg: &str, lv: &str) -> String {
    format!("{}-{}", vg.replace('-', "--"), lv.replace('-', "--"))
}

/// The table of one logical volume; `pvs` maps the VG's pv names to devices.
fn table(vg: &V, lv: &V, pvs: &BTreeMap<&str, (PathBuf, u64)>) -> Result<Vec<dm::Target>, String> {
    let ext = vg.n("extent_size").ok_or("no extent_size")?;
    let mut t = vec![];
    for (_, seg) in lv.sections() {
        let (start, count) =
            (seg.n("start_extent").ok_or("no start_extent")?, seg.n("extent_count").ok_or("no extent_count")?);
        let kind = seg.s("type").unwrap_or_default();
        if kind != "striped" {
            return Err(format!("{kind} segments are not supported"));
        }
        let Some(V::A(stripes)) = seg.get("stripes") else { return Err("no stripes".into()) };
        let mut areas = vec![];
        for p in stripes.chunks_exact(2) {
            let (V::S(pv), V::N(pe)) = (&p[0], &p[1]) else { return Err("bad stripes".into()) };
            let (dev, pe_start) = pvs.get(pv.as_str()).ok_or(format!("{pv} is missing"))?;
            // The numbers are the disk's text: one that does not fit is no volume, not another place on the disk.
            let at = u64::try_from(*pe).ok().and_then(|pe| pe.checked_mul(ext)?.checked_add(*pe_start));
            areas.push(format!("{} {}", dev.display(), at.ok_or("an extent past the end")?));
        }
        let (kind, params) = match areas.len() {
            1 => ("linear", areas.remove(0)),
            n => ("striped", format!("{n} {} {}", seg.n("stripe_size").ok_or("no stripe_size")?, areas.join(" "))),
        };
        let (start, len) = (start.checked_mul(ext), count.checked_mul(ext));
        t.push(dm::Target {
            start: start.ok_or("a segment past the end")?,
            len: len.ok_or("a segment too long")?,
            kind,
            params,
        });
    }
    Ok(t)
}

/// Volumes that could not be made, tried once.
static FAILED: Mutex<Vec<String>> = Mutex::new(vec![]);

/// The newest metadata of each volume group in `texts`, by its id: (id, name, group).
fn groups<'a>(texts: impl Iterator<Item = &'a str>) -> Vec<(String, String, V)> {
    let mut vgs: BTreeMap<String, (u64, String, V)> = BTreeMap::new();
    for top in texts.filter_map(parse) {
        let V::Sec(top) = top else { continue };
        for (name, vg) in top.into_iter().filter(|(_, v)| matches!(v, V::Sec(_))) {
            let (id, seq) = (vg.s("id").unwrap_or_default().to_string(), vg.n("seqno").unwrap_or(0));
            if vgs.get(&id).is_none_or(|(s, ..)| seq > *s) {
                vgs.insert(id, (seq, name, vg));
            }
        }
    }
    vgs.into_iter().map(|(id, (_, name, vg))| (id, name, vg)).collect()
}

/// The group each name stands for: the first seen with it. A second group's volumes would have the same names.
static NAMES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

fn owns(names: &mut BTreeMap<String, String>, name: &str, id: &str) -> bool {
    names.entry(name.into()).or_insert_with(|| id.into()) == id
}

/// Makes every visible logical volume it can; returns the new ones.
pub fn activate() -> Vec<PathBuf> {
    let found: Vec<(PathBuf, String, String)> =
        Sysfs.devices().into_iter().filter_map(|d| pv(&d).map(|(u, t)| (d, u, t))).collect();
    let mut made = vec![];
    for (id, name, vg) in &groups(found.iter().map(|f| f.2.as_str())) {
        if !owns(&mut NAMES.lock().unwrap(), name, id) {
            let said = format!("{name} {id}");
            if !FAILED.lock().unwrap().contains(&said) {
                log!("{name}: another volume group has this name; the one with id {id} is left alone");
                FAILED.lock().unwrap().push(said);
            }
            continue;
        }
        let mut pvs = BTreeMap::new();
        for (pv, p) in vg.get("physical_volumes").map(|v| v.sections().collect::<Vec<_>>()).unwrap_or_default() {
            let id = p.s("id").unwrap_or_default().replace('-', "");
            if let Some((dev, _, _)) = found.iter().find(|(_, u, _)| *u == id) {
                pvs.insert(pv.as_str(), (dev.clone(), p.n("pe_start").unwrap_or(0)));
            }
        }
        for (lv_name, lv) in vg.get("logical_volumes").map(|v| v.sections().collect::<Vec<_>>()).unwrap_or_default() {
            let visible = matches!(lv.get("status"), Some(V::A(s)) if s.contains(&V::S("VISIBLE".into())));
            let dm = dm_name(name, lv_name);
            if !visible || psboot_core::disk::mapped(&dm).is_some() || FAILED.lock().unwrap().contains(&dm) {
                continue;
            }
            match table(vg, lv, &pvs).and_then(|t| dm::create(&dm, &t).map_err(|e| e.to_string())) {
                Ok(dev) => {
                    log!("{name}/{lv_name} is {}", dev.display());
                    made.push(dev);
                }
                Err(e) => {
                    log!("{name}/{lv_name}: {e}");
                    FAILED.lock().unwrap().push(dm);
                }
            }
        }
    }
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    const META: &str = r#"kvg {
id = "4o3hQk-aaaa-bbbb-cccc-dddd-eeee-ffffff"
seqno = 4
format = "lvm2" # comment
status = ["RESIZEABLE", "READ", "WRITE"]
extent_size = 8192

physical_volumes {
pv0 {
id = "Zx3Kp1-1111-2222-3333-4444-5555-666666"
device = "/dev/mapper/luks-x"
pe_start = 2048
pe_count = 7
}
}

logical_volumes {
root {
status = ["READ", "WRITE", "VISIBLE"]
segment_count = 2
segment1 {
start_extent = 0
extent_count = 2
type = "striped"
stripe_count = 1
stripes = [
"pv0", 0
]
}
segment2 {
start_extent = 2
extent_count = 1
type = "striped"
stripe_count = 1
stripes = [
"pv0", 4
]
}
}
pool {
status = ["READ", "WRITE", "VISIBLE"]
segment1 {
start_extent = 0
extent_count = 1
type = "thin-pool"
}
}
}
}
contents = "Text Format Volume Group"
version = 1
"#;

    #[test]
    fn metadata() {
        let top = parse(META).unwrap();
        assert_eq!(top.s("contents"), Some("Text Format Volume Group"));
        let (name, vg) = top.sections().next().unwrap();
        assert_eq!((name.as_str(), vg.n("seqno")), ("kvg", Some(4)));
        let pvs = BTreeMap::from([("pv0", (PathBuf::from("/dev/dm-0"), 2048))]);
        let lvs = vg.get("logical_volumes").unwrap();
        let t = table(vg, lvs.get("root").unwrap(), &pvs).unwrap();
        let t: Vec<_> = t.iter().map(|t| (t.start, t.len, t.kind, t.params.as_str())).collect();
        assert_eq!(t, [(0, 16384, "linear", "/dev/dm-0 2048"), (16384, 8192, "linear", "/dev/dm-0 34816")]);
        assert!(table(vg, lvs.get("pool").unwrap(), &pvs).is_err());
        assert!(table(vg, lvs.get("root").unwrap(), &BTreeMap::new()).is_err());
        assert_eq!(dm_name("my-vg", "root"), "my--vg-root");
        assert!(parse(&"a{".repeat(1 << 20)).is_none());
        assert!(parse(&format!("a={}", "[".repeat(1 << 20))).is_none());
        assert!(parse("a{b{c=[[1]]}}").is_some());
    }

    #[test]
    fn groups_by_id_and_name() {
        let vg = |name: &str, id: &str, seqno: u32| format!("{name} {{\nid = \"{id}\"\nseqno = {seqno}\n}}\n");
        let texts = [vg("a", "id1", 2), vg("a", "id1", 5), vg("a", "id2", 9), vg("b", "id0", 1)];
        let found = groups(texts.iter().map(String::as_str));
        let found: Vec<_> = found.iter().map(|(i, n, v)| (i.as_str(), n.as_str(), v.n("seqno").unwrap())).collect();
        assert_eq!(found, [("id0", "b", 1), ("id1", "a", 5), ("id2", "a", 9)]);
        let mut names = BTreeMap::new();
        let owners: Vec<bool> = found.iter().map(|(id, name, _)| owns(&mut names, name, id)).collect();
        assert_eq!(owners, [true, true, false]);
        assert!(owns(&mut names, "a", "id1") && !owns(&mut names, "a", "id2"));
    }

    #[test]
    fn sizes_past_what_is_there() {
        let img = std::env::temp_dir().join(format!("psboot-lvm-bad-{}", std::process::id()));
        let mut b = vec![0u8; 8192];
        let put = |b: &mut [u8], at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(&mut b, 512, LABEL);
        put(&mut b, 536, b"LVM2 001");
        // A data area, the list's end, a metadata area whose text is all there can be.
        put(&mut b, 512 + 20, &32u32.to_le_bytes());
        put(&mut b, 544 + 40, &(1u64 << 20).to_le_bytes());
        put(&mut b, 544 + 72, &4096u64.to_le_bytes());
        put(&mut b, 544 + 80, &4096u64.to_le_bytes());
        put(&mut b, 4096 + 4, MDA_MAGIC);
        put(&mut b, 4096 + 40, &512u64.to_le_bytes());
        put(&mut b, 4096 + 48, &[0xff; 8]);
        std::fs::write(&img, &b).unwrap();
        assert!(pv(&img).is_none());
        put(&mut b, 4096 + 48, &10u64.to_le_bytes());
        put(&mut b, 4096 + 512, b"v{seqno=1}");
        put(&mut b, 512 + 20, &[0xff; 4]);
        std::fs::write(&img, &b).unwrap();
        assert!(pv(&img).is_none());
        put(&mut b, 512 + 20, &32u32.to_le_bytes());
        std::fs::write(&img, &b).unwrap();
        assert_eq!(pv(&img).unwrap().1, "v{seqno=1}");
        // A first metadata area past the end of the disk, before that one.
        put(&mut b, 544 + 72, &(1u64 << 30).to_le_bytes());
        put(&mut b, 544 + 88, &4096u64.to_le_bytes());
        put(&mut b, 544 + 96, &4096u64.to_le_bytes());
        std::fs::write(&img, &b).unwrap();
        assert_eq!(pv(&img).unwrap().1, "v{seqno=1}");
        std::fs::remove_file(&img).unwrap();
    }

    /// LVM's own tools make the volume group, inactive: no device mapper needed.
    #[test]
    #[ignore = "needs root, losetup and lvm"]
    fn physical_volume() {
        let sh = |c: &str| {
            let o = std::process::Command::new("sh").arg("-c").arg(c).output().unwrap();
            assert!(o.status.success(), "{c}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let img = std::env::temp_dir().join(format!("psboot-lvm-{}", std::process::id()));
        File::create(&img).unwrap().set_len(64 << 20).unwrap();
        let dev = sh(&format!("losetup -f --show {}", img.display()));
        let vg = format!("psboot{}", std::process::id());
        let lvm = |c: &str| sh(&format!("{c} --driverloaded n -q"));
        lvm(&format!("pvcreate {dev}"));
        lvm(&format!("vgcreate {vg} {dev}"));
        lvm(&format!("lvcreate -an -Zn -L 8M -n root {vg}"));
        lvm(&format!("lvcreate -an -Zn -L 4M -n other {vg}"));
        lvm(&format!("lvextend -L +8M {vg}/root"));
        let (uuid, text) = pv(Path::new(&dev)).unwrap();
        lvm(&format!("vgremove -f {vg}"));
        sh(&format!("losetup -d {dev}"));
        std::fs::remove_file(&img).unwrap();
        let top = parse(&text).unwrap();
        let vg = top.get(&vg).unwrap();
        let p = vg.get("physical_volumes").unwrap().get("pv0").unwrap();
        assert_eq!(p.s("id").unwrap().replace('-', ""), uuid);
        let pvs = BTreeMap::from([("pv0", (PathBuf::from("/dev/x"), p.n("pe_start").unwrap()))]);
        let t = table(vg, vg.get("logical_volumes").unwrap().get("root").unwrap(), &pvs).unwrap();
        let t: Vec<_> = t.iter().map(|t| (t.start, t.len, t.params.as_str())).collect();
        assert_eq!(t, [(0, 16384, "/dev/x 2048"), (16384, 16384, "/dev/x 26624")]);
    }
}
