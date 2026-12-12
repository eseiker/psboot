//! Apple Silicon's NVRAM in its "3VVN" (v3) store, as asahi-nvram's apple-nvram reads and writes it (after XNU's
//! IONVRAMV3Handler): banks of 64 KiB, the newest generation the live one, variables appended in it with their old
//! copies marked deleted by clearing bits, so a flash bank is rewritten in place without an erase; a full bank
//! goes to the next one, erased first, with the live variables alone.
use alloc::vec::Vec;

pub const BANK: usize = 0x10000;
const SIGNATURE: &[u8; 4] = b"3VVN";
const STORE_VERSION: u8 = 1;
const VAR_START: u16 = 0x55aa;
const STORE_HEADER: usize = 24;
const VAR_HEADER: usize = 36;
const ADDED: u8 = 0x7f;
const DELETED: u8 = 0xfd;
const IN_DELETED_TRANSITION: u8 = 0xfe;

pub const SYSTEM: [u8; 16] =
    [0x40, 0xa0, 0xdd, 0xd2, 0x77, 0xf8, 0x43, 0x92, 0xb4, 0xa3, 0x1e, 0x73, 0x04, 0x20, 0x65, 0x16];
pub const COMMON: [u8; 16] =
    [0x7c, 0x43, 0x61, 0x10, 0xab, 0x2a, 0x4b, 0xbb, 0xa8, 0x80, 0xfe, 0x41, 0x99, 0x5c, 0x9f, 0x82];

#[derive(Clone, Debug, PartialEq)]
struct Var {
    state: u8,
    attrs: u32,
    guid: [u8; 16],
    key: Vec<u8>,
    value: Vec<u8>,
}

impl Var {
    fn size(&self) -> usize {
        VAR_HEADER + self.key.len() + 1 + self.value.len()
    }

    fn put(&self, v: &mut Vec<u8>) {
        v.extend(VAR_START.to_le_bytes());
        v.extend([self.state, 0]);
        v.extend(self.attrs.to_le_bytes());
        v.extend((self.key.len() as u32 + 1).to_le_bytes());
        v.extend((self.value.len() as u32).to_le_bytes());
        v.extend(self.guid);
        v.extend(crc32(&self.value).to_le_bytes());
        v.extend(&self.key);
        v.push(0);
        v.extend(&self.value);
    }
}

#[derive(Clone, Debug)]
struct Bank {
    /// Its store header as it is, the generation at 8.
    header: [u8; STORE_HEADER],
    vars: Vec<Var>,
    /// Up to where it may be written: one past the last byte that is not 0xff.
    usable: usize,
}

impl Bank {
    fn size(&self) -> usize {
        le32(&self.header, 4) as usize
    }

    fn generation(&self) -> u32 {
        le32(&self.header, 8)
    }

    fn used(&self) -> usize {
        STORE_HEADER + self.vars.iter().map(Var::size).sum::<usize>()
    }

    fn used_by(&self, guid: &[u8; 16]) -> usize {
        self.vars.iter().filter(|v| v.state == ADDED && &v.guid == guid).map(Var::size).sum()
    }

    /// The bank's bytes, 0xff after its variables.
    fn bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.size());
        v.extend(self.header);
        for var in &self.vars {
            var.put(&mut v);
        }
        v.resize(self.size(), 0xff);
        v
    }

    /// One bank of the store; None for one that is empty or not one.
    fn parse(b: &[u8]) -> Option<Bank> {
        let header: [u8; STORE_HEADER] = b.get(..STORE_HEADER)?.try_into().ok()?;
        if &header[..4] != SIGNATURE || header[14] != STORE_VERSION {
            return None;
        }
        let size = (le32(&header, 4) as usize).min(b.len());
        let (mut at, mut vars, mut usable) = (STORE_HEADER, Vec::new(), size);
        while at + VAR_HEADER < size {
            if b[at..at + VAR_HEADER].iter().all(|&c| c == 0 || c == 0xff) {
                // Room to add in place only where the flash is still erased.
                usable = (at..size).find(|&i| b[i] != 0xff).unwrap_or(size);
                break;
            }
            let h = &b[at..];
            let (name, data) = (le32(h, 8) as usize, le32(h, 12) as usize);
            if u16::from_le_bytes([h[0], h[1]]) != VAR_START || name == 0 || at + VAR_HEADER + name + data > size {
                usable = at;
                break;
            }
            let k = at + VAR_HEADER;
            let value = b[k + name..k + name + data].to_vec();
            if crc32(&value) != le32(h, 32) {
                return None;
            }
            let guid = h[16..32].try_into().unwrap();
            vars.push(Var { state: h[2], attrs: le32(h, 4), guid, key: b[k..k + name - 1].to_vec(), value });
            at = k + name + data;
        }
        Some(Bank { header, vars, usable })
    }
}

/// The store: its banks (None where one is empty or broken), the live one.
pub struct Nvram {
    banks: Vec<Option<Bank>>,
    live: usize,
}

/// Where the store is written: `erase(offset, len)` before a bank is written anew, `write(offset, bytes)`.
pub trait Flash {
    fn erase(&mut self, at: usize, len: usize) -> Result<(), &'static str>;
    fn write(&mut self, at: usize, b: &[u8]) -> Result<(), &'static str>;
}

impl Nvram {
    pub fn parse(b: &[u8]) -> Option<Nvram> {
        let banks: Vec<Option<Bank>> = b.chunks_exact(BANK).map(Bank::parse).collect();
        let live = (0..banks.len())
            .filter(|&i| banks[i].is_some())
            .max_by_key(|&i| banks[i].as_ref().unwrap().generation())?;
        Some(Nvram { banks, live })
    }

    fn bank(&self) -> &Bank {
        self.banks[self.live].as_ref().unwrap()
    }

    fn bank_mut(&mut self) -> &mut Bank {
        self.banks[self.live].as_mut().unwrap()
    }

    pub fn get(&self, guid: &[u8; 16], key: &[u8]) -> Option<&[u8]> {
        let v = self.bank().vars.iter().find(|v| v.state == ADDED && &v.guid == guid && v.key == key)?;
        Some(&v.value)
    }

    fn drop_old(&mut self, guid: &[u8; 16], key: &[u8]) -> bool {
        let mut had = false;
        for v in self.bank_mut().vars.iter_mut().filter(|v| v.state == ADDED && &v.guid == guid && v.key == key) {
            v.state &= DELETED & IN_DELETED_TRANSITION;
            had = true;
        }
        had
    }

    pub fn set(&mut self, guid: &[u8; 16], key: &[u8], value: &[u8]) {
        self.drop_old(guid, key);
        let var = Var { state: ADDED, attrs: 0, guid: *guid, key: key.to_vec(), value: value.to_vec() };
        self.bank_mut().vars.push(var);
    }

    /// Whether there was one to remove.
    pub fn remove(&mut self, guid: &[u8; 16], key: &[u8]) -> bool {
        self.drop_old(guid, key)
    }

    /// Writes the live bank where it is, or the live variables to the next bank when they do not fit.
    pub fn apply(&mut self, f: &mut dyn Flash) -> Result<(), &'static str> {
        let b = self.bank();
        let full = "the NVRAM has no room for it";
        if b.used_by(&SYSTEM) > le32(&b.header, 16) as usize || b.used_by(&COMMON) > le32(&b.header, 20) as usize {
            return Err(full);
        }
        if b.used() <= b.usable {
            return f.write(self.live * BANK, &b.bytes());
        }
        let next = (self.live + 1) % self.banks.len();
        let mut moved = b.clone();
        moved.vars.retain(|v| v.state == ADDED);
        moved.header[8..12].copy_from_slice(&(b.generation() + 1).to_le_bytes());
        moved.usable = moved.size();
        if moved.used() > moved.size() {
            return Err(full);
        }
        f.erase(next * BANK, BANK)?;
        // The signature last: a bank cut off before it has none, so the old one stays the live one.
        let (bytes, sig) = (moved.bytes(), SIGNATURE.len());
        f.write(next * BANK + sig, &bytes[sig..])?;
        f.write(next * BANK, &bytes[..sig])?;
        self.banks[next] = Some(moved);
        self.live = next;
        Ok(())
    }
}

/// The CRC-32 zlib and Apple's NVRAM use.
fn crc32(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, &x| (0..8).fold(c ^ x as u32, |c, _| (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg())))
}

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn header(generation: u32) -> Vec<u8> {
        let mut h = SIGNATURE.to_vec();
        h.extend((BANK as u32).to_le_bytes());
        h.extend(generation.to_le_bytes());
        h.extend([0xfe, 0, STORE_VERSION, 0]);
        h.extend(0x8000u32.to_le_bytes());
        h.extend(0x8000u32.to_le_bytes());
        h
    }

    /// The flash, the erases done, the bytes it still takes before the power goes.
    struct Mem(Vec<u8>, usize, usize);

    impl Flash for Mem {
        fn erase(&mut self, at: usize, len: usize) -> Result<(), &'static str> {
            if self.2 == 0 {
                return Err("power cut");
            }
            self.0[at..at + len].fill(0xff);
            self.1 += 1;
            Ok(())
        }

        /// As a NOR flash: bits only clear.
        fn write(&mut self, at: usize, b: &[u8]) -> Result<(), &'static str> {
            let n = b.len().min(self.2);
            for (d, s) in self.0[at..at + n].iter_mut().zip(b) {
                *d &= s;
            }
            self.2 -= n;
            if n < b.len() { Err("power cut") } else { Ok(()) }
        }
    }

    #[test]
    fn crc() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn in_place() {
        let mut flash = vec![0xffu8; 2 * BANK];
        flash[..STORE_HEADER].copy_from_slice(&header(3));
        let mut m = Mem(flash, 0, usize::MAX);
        for value in [&b"a:b:c"[..], b"d:e:f"] {
            let mut nv = Nvram::parse(&m.0).unwrap();
            nv.set(&SYSTEM, b"alt-boot-volume", value);
            nv.apply(&mut m).unwrap();
        }
        let nv = Nvram::parse(&m.0).unwrap();
        assert_eq!((nv.live, m.1), (0, 0));
        assert_eq!(nv.get(&SYSTEM, b"alt-boot-volume"), Some(&b"d:e:f"[..]));
        assert_eq!(nv.bank().vars.len(), 2);
        let mut nv = Nvram::parse(&m.0).unwrap();
        assert!(nv.remove(&SYSTEM, b"alt-boot-volume"));
        nv.apply(&mut m).unwrap();
        assert_eq!(Nvram::parse(&m.0).unwrap().get(&SYSTEM, b"alt-boot-volume"), None);
    }

    /// Bank 0 (generation 3) with one variable, then bytes that are not 0xff: no room to add; bank 1 older.
    fn full() -> Vec<u8> {
        let mut flash = vec![0u8; 2 * BANK];
        flash[..STORE_HEADER].copy_from_slice(&header(3));
        flash[BANK..BANK + STORE_HEADER].copy_from_slice(&header(2));
        let mut b = vec![];
        Var { state: ADDED, attrs: 0, guid: COMMON, key: b"k".to_vec(), value: b"v".to_vec() }.put(&mut b);
        flash[STORE_HEADER..STORE_HEADER + b.len()].copy_from_slice(&b);
        flash
    }

    #[test]
    fn next_bank() {
        let mut m = Mem(full(), 0, usize::MAX);
        let mut nv = Nvram::parse(&m.0).unwrap();
        assert_eq!(nv.bank().usable, nv.bank().used());
        nv.set(&SYSTEM, b"alt-boot-volume", b"x");
        nv.apply(&mut m).unwrap();
        let nv = Nvram::parse(&m.0).unwrap();
        assert_eq!((nv.live, nv.bank().generation(), m.1), (1, 4, 1));
        assert_eq!((nv.get(&COMMON, b"k"), nv.get(&SYSTEM, b"alt-boot-volume")), (Some(&b"v"[..]), Some(&b"x"[..])));
    }

    #[test]
    fn cut_while_moving() {
        let vars = 2 * VAR_HEADER + b"k\0v".len() + b"alt-boot-volume\0x".len();
        // Before the erase, in the header, in a variable, after the variables, before and in the signature.
        for cut in [0, 6, STORE_HEADER + 3, STORE_HEADER + vars - 4, BANK - 4, BANK - 3, BANK - 1] {
            let mut m = Mem(full(), 0, cut);
            let mut nv = Nvram::parse(&m.0).unwrap();
            nv.set(&SYSTEM, b"alt-boot-volume", b"x");
            assert!(nv.apply(&mut m).is_err());
            let nv = Nvram::parse(&m.0).unwrap();
            assert_eq!((nv.live, nv.bank().generation()), (0, 3), "cut after {cut} bytes");
            assert_eq!((nv.get(&COMMON, b"k"), nv.get(&SYSTEM, b"alt-boot-volume")), (Some(&b"v"[..]), None));
        }
    }
}
