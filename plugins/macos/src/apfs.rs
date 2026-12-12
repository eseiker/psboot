//! The systems a Mac boots: APFS volume groups in the APFS containers of a disk's GPT, as asahi-bless finds them.
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// The APFS partition type, as the GPT has its bytes.
pub const APFS: [u8; 16] = [0xef, 0x57, 0x34, 0x7c, 0, 0, 0xaa, 0x11, 0xaa, 0x11, 0, 0x30, 0x65, 0x43, 0xec, 0xac];

/// A partition of a GPT: its number (from 1), type and own GUID as the table has their bytes, first and last
/// sector.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub n: usize,
    pub kind: [u8; 16],
    pub id: [u8; 16],
    pub first: u64,
    pub last: u64,
}

/// The partitions of a GPT, `read(offset, buf)` reading the disk, `sector` its logical block size.
pub fn gpt(read: &dyn Fn(u64, &mut [u8]) -> bool, sector: u64) -> Vec<Part> {
    let mut h = [0u8; 92];
    if !read(sector, &mut h) || &h[..8] != b"EFI PART" {
        return vec![];
    }
    let (at, count, size) = (le64(&h, 72), le32(&h, 80) as usize, le32(&h, 84) as usize);
    if !(128..=4096).contains(&size) || count > 1024 {
        return vec![];
    }
    let mut t = vec![0u8; count * size];
    if !read(at * sector, &mut t) {
        return vec![];
    }
    let parts = t.chunks_exact(size).enumerate();
    let part = |(i, e): (usize, &[u8])| Part {
        n: i + 1,
        kind: e[..16].try_into().unwrap(),
        id: e[16..32].try_into().unwrap(),
        first: le64(e, 32),
        last: le64(e, 40),
    };
    parts.map(part).filter(|p| p.kind != [0; 16]).collect()
}

/// A volume group with a system volume, by that volume's name.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub id: [u8; 16],
    pub name: String,
}

const NX_MAGIC: &[u8; 4] = b"NXSB";
const NX_SIZE: usize = 1408;
const MAX_FILE_SYSTEMS: usize = 100;
const ROLE_SYSTEM: u16 = 1;
const BTREE_ROOT: u16 = 1;
const BTREE_FIXED_KV: u16 = 4;
const BTREE_NODE: usize = 56;
const BTREE_INFO: usize = 40;

/// The volume groups with a system of the APFS container `read` reads.
pub fn groups(read: &dyn Fn(u64, &mut [u8]) -> bool) -> Vec<Group> {
    let mut sb = vec![0u8; NX_SIZE];
    if !read(0, &mut sb) || &sb[32..36] != NX_MAGIC {
        return vec![];
    }
    let bs = le32(&sb, 36) as u64;
    if !(4096..=65536).contains(&bs) {
        return vec![];
    }
    // The newest superblock in the checkpoint area.
    let (base, blocks) = (le64(&sb, 112), le32(&sb, 104) as u64);
    let mut c = vec![0u8; NX_SIZE];
    for i in 0..blocks.min(1024) {
        if read((base + i) * bs, &mut c) && &c[32..36] == NX_MAGIC && le64(&c, 16) > le64(&sb, 16) {
            sb.copy_from_slice(&c);
        }
    }
    let mut omap = [0u8; 88];
    let mut node = vec![0u8; bs as usize];
    if !read(le64(&sb, 160) * bs, &mut omap) || !read(le64(&omap, 48) * bs, &mut node) {
        return vec![];
    }
    let mut found: Vec<Group> = vec![];
    let mut asb = vec![0u8; bs as usize];
    for i in 0..MAX_FILE_SYSTEMS {
        let oid = le64(&sb, 184 + 8 * i);
        let Some(at) = (oid != 0).then(|| lookup(&node, oid)).flatten() else { continue };
        if !read(at * bs, &mut asb) {
            continue;
        }
        let id: [u8; 16] = asb[1008..1024].try_into().unwrap();
        let name = &asb[704..832];
        let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
        let (Ok(name), false) = (core::str::from_utf8(name), id == [0; 16]) else { continue };
        let system = le16(&asb, 964) == ROLE_SYSTEM;
        if system && !found.iter().any(|g| g.id == id) {
            found.push(Group { id, name: name.into() });
        }
    }
    found
}

/// The block of object `oid` in an object map's root leaf (asahi-bless reads no deeper).
fn lookup(node: &[u8], oid: u64) -> Option<u64> {
    let flags = le16(node, 32);
    if le16(node, 34) != 0 || flags & BTREE_FIXED_KV == 0 {
        return None;
    }
    let toc = le16(node, 40) as usize + BTREE_NODE;
    let keys = toc + le16(node, 42) as usize;
    let vals = node.len() - if flags & BTREE_ROOT != 0 { BTREE_INFO } else { 0 };
    let count = (le32(node, 36) as usize).min(node.len().saturating_sub(BTREE_NODE) / 4);
    (0..count).find_map(|i| {
        let e = toc + i * 4;
        let (k, v) = (keys + le16(node, e) as usize, vals.checked_sub(le16(node, e + 2) as usize)?);
        (node.get(k..k + 8)? == oid.to_le_bytes()).then(|| node.get(v + 8..v + 16).map(|p| le64(p, 0)))?
    })
}

fn le16(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |s| u16::from_le_bytes(s.try_into().unwrap()))
}

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn le64(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        let mut disk = vec![0u8; 4096 * 4];
        disk[4096..4104].copy_from_slice(b"EFI PART");
        disk[4096 + 72..4096 + 80].copy_from_slice(&2u64.to_le_bytes());
        disk[4096 + 80..4096 + 84].copy_from_slice(&2u32.to_le_bytes());
        disk[4096 + 84..4096 + 88].copy_from_slice(&128u32.to_le_bytes());
        disk[8192 + 128..8192 + 144].copy_from_slice(&APFS);
        disk[8192 + 144..8192 + 160].copy_from_slice(&[7; 16]);
        disk[8192 + 160..8192 + 168].copy_from_slice(&6u64.to_le_bytes());
        disk[8192 + 168..8192 + 176].copy_from_slice(&9u64.to_le_bytes());
        let read = |at: u64, b: &mut [u8]| {
            let at = at as usize;
            b.copy_from_slice(&disk[at..at + b.len()]);
            true
        };
        assert_eq!(gpt(&read, 4096), vec![Part { n: 2, kind: APFS, id: [7; 16], first: 6, last: 9 }]);
    }

    #[test]
    fn leaf() {
        // A root leaf with fixed-size entries: two keys, oid 5 at block 77 and oid 9 at block 99.
        let mut n = vec![0u8; 4096];
        n[32..34].copy_from_slice(&(BTREE_ROOT | BTREE_FIXED_KV).to_le_bytes());
        n[36..40].copy_from_slice(&2u32.to_le_bytes());
        n[40..42].copy_from_slice(&0u16.to_le_bytes());
        n[42..44].copy_from_slice(&8u16.to_le_bytes());
        let (toc, keys, vals) = (BTREE_NODE, BTREE_NODE + 8, 4096 - BTREE_INFO);
        for (i, (oid, block)) in [(5u64, 77u64), (9, 99)].into_iter().enumerate() {
            let (k, v) = (16 * i, 16 * (i + 1));
            n[toc + 4 * i..toc + 4 * i + 2].copy_from_slice(&(k as u16).to_le_bytes());
            n[toc + 4 * i + 2..toc + 4 * i + 4].copy_from_slice(&(v as u16).to_le_bytes());
            n[keys + k..keys + k + 8].copy_from_slice(&oid.to_le_bytes());
            n[vals - v + 8..vals - v + 16].copy_from_slice(&block.to_le_bytes());
        }
        assert_eq!((lookup(&n, 5), lookup(&n, 9), lookup(&n, 6)), (Some(77), Some(99), None));
        // A key count from the disk past what the node holds is not walked.
        n[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!((lookup(&n, 9), lookup(&n, 6)), (Some(99), None));
    }
}
