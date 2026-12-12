//! LUKS1 and LUKS2 volumes opened read-only with a passphrase, as `cryptsetup open --readonly` would; the
//! passphrases go on to the entry's initrd so that systemd-cryptsetup does not ask again.
use crate::dm;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use base64ct::{Base64, Encoding};
use psboot_blk::root::{Disks, Sysfs};
use psboot_core::cpio::{self, Entry};
use psboot_json::Json;
use sha2::Digest;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::ops::RangeInclusive;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAGIC: &[u8] = b"LUKS\xba\xbe";
/// A LUKS2 secondary header's, and where cryptsetup looks for one when the first header gives no size.
const MAGIC2: &[u8] = b"SKUL\xba\xbe";
const SECONDARY_AT: [u64; 9] = [0x4000, 0x8000, 0x10000, 0x20000, 0x40000, 0x80000, 0x100000, 0x200000, 0x400000];
/// A LUKS2 header's checksum.
const CSUM: std::ops::Range<usize> = 448..512;
/// What LUKS splits a key into; with none, the key would be the same whatever the passphrase.
const STRIPES: u64 = 4000;
/// What a real volume keeps to: a key's bytes, PBKDF2's rounds, Argon2's memory (KiB) and memory × passes.
const KEY: RangeInclusive<u64> = 16..=64;
const ROUNDS: u64 = 1 << 28;
const MEMORY: u64 = 4 << 20;
const WORK: u64 = 1 << 30;
/// The most of a LUKS2 header's JSON area read.
const JSON_MAX: usize = 4 << 20;

fn bad(what: &str) -> io::Error {
    io::Error::other(format!("LUKS header: {what}"))
}

fn within(v: u64, r: RangeInclusive<u64>, what: &str) -> io::Result<u64> {
    if r.contains(&v) { Ok(v) } else { Err(bad(what)) }
}

/// A UUID or a cipher: nothing that adds words to a device mapper table or leaves a directory.
fn word(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || b":_-()".contains(&c))
}

#[derive(Clone, Copy)]
enum Hash {
    Sha1,
    Sha256,
    Sha512,
}

impl Hash {
    fn named(s: &str) -> io::Result<Hash> {
        match s.to_ascii_lowercase().as_str() {
            "sha1" => Ok(Hash::Sha1),
            "sha256" => Ok(Hash::Sha256),
            "sha512" => Ok(Hash::Sha512),
            _ => Err(io::Error::other(format!("hash {s} is not supported"))),
        }
    }

    fn pbkdf2(self, pass: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) {
        match self {
            Hash::Sha1 => pbkdf2::pbkdf2_hmac::<sha1::Sha1>(pass, salt, rounds, out),
            Hash::Sha256 => pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pass, salt, rounds, out),
            Hash::Sha512 => pbkdf2::pbkdf2_hmac::<sha2::Sha512>(pass, salt, rounds, out),
        }
    }

    fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        fn d<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut h = D::new();
            parts.iter().for_each(|p| h.update(p));
            h.finalize().to_vec()
        }
        match self {
            Hash::Sha1 => d::<sha1::Sha1>(parts),
            Hash::Sha256 => d::<sha2::Sha256>(parts),
            Hash::Sha512 => d::<sha2::Sha512>(parts),
        }
    }
}

/// The anti-forensic splitter's merge: `stripes` copies of the key, each
/// but the last hashed into the next.
fn af_merge(src: &[u8], len: usize, stripes: usize, h: Hash) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    for s in 0..stripes {
        buf.iter_mut().zip(&src[s * len..(s + 1) * len]).for_each(|(b, x)| *b ^= x);
        if s + 1 < stripes {
            let size = h.digest(&[]).len();
            buf = buf
                .chunks(size)
                .enumerate()
                .flat_map(|(i, c)| h.digest(&[&(i as u32).to_be_bytes(), c])[..c.len()].to_vec())
                .collect();
        }
    }
    buf
}

/// aes-xts-plain64 decryption of 512-byte sectors numbered from 0.
fn xts_decrypt(key: &[u8], data: &mut [u8]) -> io::Result<()> {
    fn run<C: BlockCipherDecrypt + BlockCipherEncrypt + KeyInit>(key: &[u8], data: &mut [u8]) {
        let (k1, k2) = key.split_at(key.len() / 2);
        let (c1, c2) = (C::new_from_slice(k1).unwrap(), C::new_from_slice(k2).unwrap());
        for (n, sector) in data.chunks_mut(512).enumerate() {
            let mut t = [0u8; 16];
            t[..8].copy_from_slice(&(n as u64).to_le_bytes());
            let mut tb = Array::try_from(&t[..]).unwrap();
            c2.encrypt_block(&mut tb);
            t.copy_from_slice(&tb);
            for block in sector.chunks_exact_mut(16) {
                block.iter_mut().zip(&t).for_each(|(b, x)| *b ^= x);
                let mut b = Array::try_from(&*block).unwrap();
                c1.decrypt_block(&mut b);
                block.copy_from_slice(&b);
                block.iter_mut().zip(&t).for_each(|(b, x)| *b ^= x);
                // t *= x in GF(2^128), little-endian.
                let carry = t[15] >> 7;
                for i in (1..16).rev() {
                    t[i] = t[i] << 1 | t[i - 1] >> 7;
                }
                t[0] = t[0] << 1 ^ if carry == 1 { 0x87 } else { 0 };
            }
        }
    }
    match key.len() {
        32 => run::<aes::Aes128>(key, data),
        64 => run::<aes::Aes256>(key, data),
        n => return Err(io::Error::other(format!("{}-byte XTS keys are not supported", n))),
    }
    Ok(())
}

/// A keyslot's key material, decrypted and merged into the volume key.
fn material(f: &File, at: u64, key: &[u8], cipher: &str, len: usize, stripes: u64, h: Hash) -> io::Result<Vec<u8>> {
    if cipher != "aes-xts-plain64" {
        return Err(io::Error::other(format!("keyslot cipher {cipher} is not supported")));
    }
    let stripes = within(stripes, STRIPES..=STRIPES, "stripes")? as usize;
    let mut m = vec![0u8; (len * stripes).next_multiple_of(512)];
    f.read_exact_at(&mut m, at)?;
    xts_decrypt(key, &mut m)?;
    Ok(af_merge(&m, len, stripes, h))
}

pub struct Volume {
    pub dev: PathBuf,
    pub uuid: String,
    pub label: String,
    hdr: Vec<u8>,
    json: Option<Json>,
}

fn text(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or_default());
    s.trim().chars().filter(|c| !c.is_control()).collect()
}

fn be(b: &[u8], at: usize, n: usize) -> u64 {
    b[at..at + n].iter().fold(0, |a, &x| a << 8 | x as u64)
}

/// The LUKS2 header cryptsetup would use: of the two whose checksums match, the later one.
fn luks2(f: &File) -> Option<(Vec<u8>, Json)> {
    let first = luks2_at(f, 0, MAGIC);
    let second = match &first {
        Some((h, _)) => luks2_at(f, be(h, 8, 8), MAGIC2),
        None => SECONDARY_AT.iter().find_map(|&at| luks2_at(f, at, MAGIC2)),
    };
    let mut both: Vec<_> = [first, second].into_iter().flatten().collect();
    both.sort_by_key(|(h, _)| std::cmp::Reverse(be(h, 16, 8)));
    both.into_iter().find_map(|(h, j)| Some((h, Json::parse(&j)?)))
}

/// The LUKS2 header at `at`, its binary part and its JSON, if its checksum matches.
fn luks2_at(f: &File, at: u64, magic: &[u8]) -> Option<(Vec<u8>, String)> {
    let mut hdr = vec![0u8; 4096];
    f.read_exact_at(&mut hdr, at).ok()?;
    if &hdr[..6] != magic || be(&hdr, 6, 2) != 2 || be(&hdr, 256, 8) != at {
        return None;
    }
    let size = be(&hdr, 8, 8) as usize;
    let mut j = vec![0u8; size.checked_sub(4096).filter(|&n| n < JSON_MAX)?];
    f.read_exact_at(&mut j, at + 4096).ok()?;
    let mut zeroed = hdr.clone();
    zeroed[CSUM].fill(0);
    let sum = Hash::named(&text(&hdr[72..104])).ok()?.digest(&[&zeroed, &j]);
    (hdr[CSUM][..sum.len()] == sum[..]).then(|| (hdr, text(&j)))
}

impl Volume {
    pub fn read(dev: &Path) -> Option<Volume> {
        let f = File::open(dev).ok()?;
        let mut hdr = vec![0u8; 4096];
        f.read_exact_at(&mut hdr, 0).ok()?;
        if &hdr[..6] != MAGIC {
            return None;
        }
        let (hdr, json, label) = match be(&hdr, 6, 2) {
            1 => (hdr, None, String::new()),
            2 => {
                let (hdr, json) = luks2(&f)?;
                let label = text(&hdr[24..72]);
                (hdr, Some(json), label)
            }
            _ => return None,
        };
        let uuid = text(&hdr[168..208]);
        word(&uuid).then(|| Volume { dev: dev.into(), uuid, label, hdr, json })
    }

    /// The name systemd-cryptsetup gives it from rd.luks.uuid=.
    pub fn name(&self) -> String {
        format!("luks-{}", self.uuid)
    }

    pub fn is_open(&self) -> bool {
        psboot_core::disk::mapped(&self.name()).is_some()
    }

    /// The volume key and the dm-crypt table, or None for a wrong passphrase.
    fn unlock(&self, pass: &[u8]) -> io::Result<Option<dm::Target>> {
        let f = File::open(&self.dev)?;
        let sectors = dm::sectors(&self.dev)?;
        match &self.json {
            None => self.unlock1(&f, pass, sectors),
            Some(j) => unlock2(j, &f, pass, sectors, &self.dev),
        }
    }

    fn unlock1(&self, f: &File, pass: &[u8], sectors: u64) -> io::Result<Option<dm::Target>> {
        let h = &self.hdr;
        let cipher = format!("{}-{}", text(&h[8..40]), text(&h[40..72]));
        let hash = Hash::named(&text(&h[72..104]))?;
        let (payload, len) = (be(h, 104, 4), within(be(h, 108, 4), KEY, "key size")? as usize);
        let rounds = |v: u64| within(v, 1..=ROUNDS, "iterations").map(|v| v as u32);
        let size = sectors.checked_sub(payload).filter(|_| word(&cipher)).ok_or_else(|| bad("payload or cipher"))?;
        for s in h[208..208 + 8 * 48].chunks_exact(48) {
            if be(s, 0, 4) != 0x00ac_71f3 {
                continue;
            }
            let mut k = vec![0u8; len];
            hash.pbkdf2(pass, &s[8..40], rounds(be(s, 4, 4))?, &mut k);
            let mk = material(f, be(s, 40, 4) * 512, &k, &cipher, len, be(s, 44, 4), hash)?;
            let mut d = [0u8; 20];
            hash.pbkdf2(&mk, &h[132..164], rounds(be(h, 164, 4))?, &mut d);
            if d == h[112..132] {
                let params = format!("{cipher} {} 0 {} {payload}", hex(&mk), self.dev.display());
                return Ok(Some(dm::Target { start: 0, len: size, kind: "crypt", params }));
            }
        }
        Ok(None)
    }

    /// Opens it read-only; false for a wrong passphrase.
    pub fn open(&self, pass: &[u8]) -> io::Result<bool> {
        // Another with an open one's UUID (a copy, a fake) would pass for it, and its passphrase go to that disk.
        if self.is_open() {
            return Err(io::Error::other(format!("a volume with the UUID {} is open already", self.uuid)));
        }
        let Some(t) = self.unlock(pass)? else { return Ok(false) };
        let dev = dm::create(&self.name(), &[t])?;
        psboot_core::log!("{} is open as {}", self.dev.display(), dev.display());
        KEYS.lock().unwrap().push(Key { name: self.name(), dev: self.dev.clone(), pass: pass.to_vec() });
        Ok(true)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The whole numbers below this are exact in a JSON number, which psboot-json has as a float.
const EXACT: f64 = (1u64 << 53) as f64;

/// A whole number: a JSON one below EXACT, or one in a string, as LUKS2 writes those of 64 bits.
fn num(v: &Json) -> Option<u64> {
    match v {
        Json::Num(n) if n.fract() == 0.0 && (0.0..EXACT).contains(n) => Some(*n as u64),
        Json::Str(s) => s.parse().ok(),
        _ => None,
    }
}

/// A number at `v`, within `r`.
fn number(v: Option<&Json>, what: &str, r: RangeInclusive<u64>) -> io::Result<u64> {
    within(v.and_then(num).ok_or_else(|| bad(what))?, r, what)
}

/// One that may not be there; one that is there and no number is an error, with nothing put in its place.
fn given(v: Option<&Json>, what: &str) -> io::Result<Option<u64>> {
    v.map(|v| num(v).ok_or_else(|| bad(what))).transpose()
}

fn b64(v: Option<&str>) -> io::Result<Vec<u8>> {
    Base64::decode_vec(v.unwrap_or_default()).map_err(|_| bad("base64"))
}

fn unlock2(j: &Json, f: &File, pass: &[u8], sectors: u64, dev: &Path) -> io::Result<Option<dm::Target>> {
    let slots = j.obj("keyslots").ok_or_else(|| bad("keyslots"))?;
    // LUKS2 has 32 at most.
    for (id, s) in order(slots).into_iter().take(32) {
        if s.str("type") != Some("luks2") {
            continue;
        }
        let Some(digest) = j
            .obj("digests")
            .and_then(|d| d.values().find(|d| d.list("keyslots").iter().any(|k| k.as_str() == Some(id.as_str()))))
        else {
            continue;
        };
        let mk = keyslot(s, f, pass)?;
        if is_key(digest, &mk)? {
            return segment(j, digest, &mk, sectors, dev).map(Some);
        }
    }
    Ok(None)
}

/// The keyslots as cryptsetup tries them: priority 2 (prefer) before 1 (normal, the default), each by number (in
/// cryptsetup the header's order, mostly that); 0 (ignore) only when asked for by number, as psboot never is.
fn order(slots: &BTreeMap<String, Json>) -> Vec<(&String, &Json)> {
    let mut o: Vec<_> = slots.iter().filter(|(_, s)| s.num("priority") != Some(0.0)).collect();
    o.sort_by_key(|(id, s)| (s.num("priority") != Some(2.0), id.parse::<u64>().unwrap_or(u64::MAX)));
    o
}

/// What the keyslot `s` holds, decrypted with `pass`: the volume key if that is its passphrase.
fn keyslot(s: &Json, f: &File, pass: &[u8]) -> io::Result<Vec<u8>> {
    let part = |k: &str| s.get(k).unwrap_or(&Json::Null);
    let (area, af) = (part("area"), part("af"));
    let k = kdf(part("kdf"), pass, number(area.get("key_size"), "area key_size", KEY)? as usize)?;
    let len = number(s.get("key_size"), "key_size", KEY)? as usize;
    let stripes = af.get("stripes").and_then(num).ok_or_else(|| bad("stripes"))?;
    let at = area.get("offset").and_then(num).ok_or_else(|| bad("area offset"))?;
    let cipher = area.str("encryption").unwrap_or_default();
    material(f, at, &k, cipher, len, stripes, Hash::named(af.str("hash").unwrap_or_default())?)
}

/// The `len`-byte key `kdf` makes of `pass`.
fn kdf(kdf: &Json, pass: &[u8], len: usize) -> io::Result<Vec<u8>> {
    let mut k = vec![0u8; len];
    let salt = b64(kdf.str("salt"))?;
    match kdf.str("type").unwrap_or_default() {
        "pbkdf2" => {
            let rounds = number(kdf.get("iterations"), "iterations", 1..=ROUNDS)? as u32;
            Hash::named(kdf.str("hash").unwrap_or_default())?.pbkdf2(pass, &salt, rounds, &mut k)
        }
        t @ ("argon2i" | "argon2id") => {
            let algo = if t == "argon2i" { argon2::Algorithm::Argon2i } else { argon2::Algorithm::Argon2id };
            // A header asking for more than there is free would have the kernel kill psboot.
            let free = psboot_core::meminfo("MemAvailable").unwrap_or_else(psboot_core::room);
            let memory = number(kdf.get("memory"), "memory", 8..=MEMORY.min(free >> 10))?;
            let time = number(kdf.get("time"), "time", 1..=WORK / memory)?;
            let cpus = number(kdf.get("cpus"), "cpus", 1..=64)?;
            let params = argon2::Params::new(memory as u32, time as u32, cpus as u32, Some(len))
                .map_err(|e| bad(&e.to_string()))?;
            argon2::Argon2::new(algo, argon2::Version::V0x13, params)
                .hash_password_into(pass, &salt, &mut k)
                .map_err(|e| bad(&e.to_string()))?;
        }
        t => return Err(bad(&format!("KDF {t} is not supported"))),
    }
    Ok(k)
}

/// Whether `mk` is the volume key `digest` is of.
fn is_key(digest: &Json, mk: &[u8]) -> io::Result<bool> {
    // An empty digest would match whatever the key.
    let want = b64(digest.str("digest"))?;
    within(want.len() as u64, 20..=64, "digest")?;
    let mut d = vec![0u8; want.len()];
    let rounds = number(digest.get("iterations"), "digest iterations", 1..=ROUNDS)? as u32;
    Hash::named(digest.str("hash").unwrap_or_default())?.pbkdf2(mk, &b64(digest.str("salt"))?, rounds, &mut d);
    Ok(d == want)
}

/// The dm-crypt target of the segment `digest` names, `mk` its key, on `dev` of `sectors`.
fn segment(j: &Json, digest: &Json, mk: &[u8], sectors: u64, dev: &Path) -> io::Result<dm::Target> {
    let seg = digest
        .list("segments")
        .first()
        .and_then(Json::as_str)
        .and_then(|id| j.get("segments")?.get(id))
        .ok_or_else(|| bad("segment"))?;
    let off = seg.get("offset").and_then(num).ok_or_else(|| bad("segment offset"))? / 512;
    let sector = given(seg.get("sector_size"), "segment sector_size")?.unwrap_or(512);
    let cipher = seg.str("encryption").filter(|c| word(c) && [512, 1024, 2048, 4096].contains(&sector));
    let cipher = cipher.ok_or_else(|| bad("segment encryption or sector_size"))?;
    let len = match seg.str("size") {
        Some("dynamic") => {
            sectors.checked_sub(off).ok_or_else(|| bad("segment offset"))? / (sector / 512) * (sector / 512)
        }
        _ => seg.get("size").and_then(num).ok_or_else(|| bad("segment size"))? / 512,
    };
    let tweak = given(seg.get("iv_tweak"), "segment iv_tweak")?.unwrap_or(0);
    let mut params = format!("{cipher} {} {tweak} {} {off}", hex(mk), dev.display());
    if sector != 512 {
        params += &format!(" 1 sector_size:{sector}");
    }
    Ok(dm::Target { start: 0, len, kind: "crypt", params })
}

/// Every LUKS volume not open yet.
pub fn locked() -> Vec<Volume> {
    let all: Vec<Volume> = Sysfs.devices().iter().filter_map(|d| Volume::read(d)).filter(|v| !v.is_open()).collect();
    // Two with one UUID: one has a copy of the other's header, and its passphrase would open either.
    let twice: Vec<String> =
        all.iter().filter(|v| all.iter().filter(|o| o.uuid == v.uuid).count() > 1).map(|v| v.uuid.clone()).collect();
    all.into_iter().filter(|v| !twice.contains(&v.uuid)).collect()
}

/// A passphrase that opened a volume, with the volume's name and its device.
struct Key {
    name: String,
    dev: PathBuf,
    pass: Vec<u8>,
}

static KEYS: Mutex<Vec<Key>> = Mutex::new(vec![]);

/// The whole disks `dev` is on: a partition's, those under a mapped device.
fn disks(dev: &Path, sys: &Path) -> Vec<String> {
    let name = fs::canonicalize(dev).ok().and_then(|d| Some(d.file_name()?.to_string_lossy().into_owned()));
    let Some(at) = name.as_ref().map(|n| sys.join(n)).filter(|a| a.exists()) else { return vec![] };
    let under: Vec<PathBuf> = fs::read_dir(at.join("slaves"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| Path::new("/dev").join(e.file_name()))
        .collect();
    if !under.is_empty() {
        return under.iter().flat_map(|d| disks(d, sys)).collect();
    }
    let whole = at
        .join("partition")
        .exists()
        .then(|| fs::canonicalize(&at).ok()?.parent()?.file_name().map(|n| n.to_string_lossy().into_owned()));
    whole.flatten().or(name).into_iter().collect()
}

/// The initrd with the passphrases of the volumes on `dev`'s disks added as
/// /etc/cryptsetup-keys.d/<name>.key, where systemd-cryptsetup looks before it asks; the same when
/// there are none. An entry from elsewhere (another disk, the network) gets none.
pub fn with_keys(initrd: &Path, dev: &Path) -> io::Result<PathBuf> {
    let sys = Path::new("/sys/class/block");
    let on = disks(dev, sys);
    let keys = KEYS.lock().unwrap();
    let keys: Vec<_> = keys.iter().filter(|k| disks(&k.dev, sys).iter().any(|x| on.contains(x))).collect();
    if keys.is_empty() {
        return Ok(initrd.into());
    }
    let names: Vec<String> = keys.iter().map(|k| format!("etc/cryptsetup-keys.d/{}.key", k.name)).collect();
    let dirs = [Entry::new("etc", cpio::DIR | 0o755, &[]), Entry::new("etc/cryptsetup-keys.d", cpio::DIR | 0o700, &[])];
    // An archive starts at a multiple of 4.
    let len = fs::metadata(initrd)?.len();
    let mut more = vec![0; (len.next_multiple_of(4) - len) as usize];
    let files = names.iter().zip(&keys).map(|(n, k)| Entry::new(n, cpio::FILE | 0o400, &k.pass));
    more.extend(cpio::write(dirs.into_iter().chain(files))?);
    let out = PathBuf::from("/tmp/psboot-initrd");
    fs::create_dir_all("/tmp")?;
    cpio::append_to(initrd, &more, &out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn keyslot_order() {
        let j = Json::parse(
            r#"{"10": {}, "2": {"priority": 1}, "1": {"priority": 2}, "0": {"priority": 0}, "3": {"priority": 2}}"#,
        )
        .unwrap();
        let Json::Obj(slots) = j else { panic!() };
        let ids: Vec<&str> = order(&slots).into_iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["1", "3", "2", "10"]);
    }

    /// Headers made to open with any passphrase, or to ask for more than there is.
    #[test]
    fn fakes() {
        let img = std::env::temp_dir().join(format!("psboot-luks-fake-{}", std::process::id()));
        let mut h = vec![0u8; 1 << 20];
        let put = |h: &mut [u8], at: usize, b: &[u8]| h[at..at + b.len()].copy_from_slice(b);
        put(&mut h, 0, b"LUKS\xba\xbe\0\x01aes");
        put(&mut h, 40, b"xts-plain64");
        put(&mut h, 72, b"sha256");
        put(&mut h, 104, &[0, 0, 0, 8, 0, 0, 0, 64]);
        // The digest of a key of zeros, which is what no stripes make.
        let mut d = [0u8; 20];
        Hash::Sha256.pbkdf2(&[0; 64], &[0; 32], 1, &mut d);
        put(&mut h, 112, &d);
        put(&mut h, 164, &[0, 0, 0, 1, b'a', b'-', b'1']);
        put(&mut h, 208, &[0, 0xac, 0x71, 0xf3, 0, 0, 0, 1]);
        put(&mut h, 208 + 40, &[0, 0, 0, 1, 0, 0, 0, 0]);
        let unlock1 = |h: &[u8]| {
            fs::write(&img, h).unwrap();
            Volume::read(&img).unwrap().unlock1(&File::open(&img).unwrap(), b"any", 2048)
        };
        assert!(unlock1(&h).is_err(), "no stripes");
        put(&mut h, 208 + 44, &4000u32.to_be_bytes());
        assert!(unlock1(&h).unwrap().is_none());
        for (at, bad) in [(108, [0xff; 4]), (108, [0; 4]), (104, [0xff; 4]), (208 + 4, [0xff; 4]), (40, *b"a b\0")] {
            let mut h = h.clone();
            put(&mut h, at, &bad);
            assert!(unlock1(&h).is_err(), "{at}");
        }
        put(&mut h, 168, b"../x");
        fs::write(&img, &h).unwrap();
        assert!(Volume::read(&img).is_none());

        let key = Base64::encode_string(&[0; 32]);
        let header = HEADER.replace("SALT", &key).replace("DIGEST", &key);
        let f = File::open(&img).unwrap();
        let unlock2 = |at: &str, v: &str| {
            let mut j = Json::parse(&header).unwrap();
            set(&mut j, at, Some(v));
            unlock2(&j, &f, b"any", 2048, &img)
        };
        assert!(unlock2("keyslots/0/type", r#""luks2""#).unwrap().is_none());
        let argon = |memory: u64, time: u64| {
            format!(r#"{{"type": "argon2id", "salt": "{key}", "memory": {memory}, "time": {time}, "cpus": 1}}"#)
        };
        for (at, bad) in [
            ("keyslots/0/af/stripes", "0"),
            ("digests/0/digest", r#""""#),
            ("keyslots/0/key_size", "0"),
            ("keyslots/0/area/key_size", "65"),
            ("keyslots/0/area/key_size", "18446744073709551615"),
            ("keyslots/0/kdf/iterations", "268435457"),
            ("keyslots/0/kdf/iterations", "18446744073709551615"),
            ("keyslots/0/kdf", &argon(1 << 40, 1)),
            ("keyslots/0/kdf", &argon(64, 1 << 40)),
        ] {
            assert!(unlock2(at, bad).is_err(), "{at}");
        }
        fs::remove_file(&img).unwrap();
    }

    /// A LUKS2 header's JSON with one keyslot, less its salt and digest.
    const HEADER: &str = r#"{
        "keyslots": {"0": {"type": "luks2", "key_size": 64, "af": {"hash": "sha256", "stripes": 4000},
            "area": {"encryption": "aes-xts-plain64", "key_size": 64, "offset": "32768"},
            "kdf": {"type": "pbkdf2", "hash": "sha256", "iterations": 1, "salt": "SALT"}}},
        "digests": {"0": {"keyslots": ["0"], "segments": ["0"], "hash": "sha256", "iterations": 1, "salt": "SALT",
            "digest": "DIGEST"}},
        "segments": {"0": {"offset": "0", "size": "dynamic", "encryption": "aes-xts-plain64"}}
    }"#;

    /// `j` with `v` at `path`, its keys with a / between; None takes what is there out.
    fn set(j: &mut Json, path: &str, v: Option<&str>) {
        let mut keys: Vec<&str> = path.split('/').collect();
        let last = keys.pop().unwrap();
        let mut at = j;
        for k in keys {
            let Json::Obj(m) = at else { panic!("{path}") };
            at = m.get_mut(k).expect(path);
        }
        let Json::Obj(m) = at else { panic!("{path}") };
        match v {
            Some(v) => m.insert(last.into(), Json::parse(v).expect(v)),
            None => m.remove(last),
        };
    }

    /// A LUKS2 header of 512 KiB at `at` in `h`, its checksum as cryptsetup makes it.
    fn put_luks2(h: &mut [u8], at: usize, magic: &[u8], seqid: u64, json: &str) {
        let (h, size) = (&mut h[at..], 1usize << 19);
        h[..6].copy_from_slice(magic);
        h[6..8].copy_from_slice(&2u16.to_be_bytes());
        h[8..16].copy_from_slice(&(size as u64).to_be_bytes());
        h[16..24].copy_from_slice(&seqid.to_be_bytes());
        h[72..78].copy_from_slice(b"sha256");
        h[168..171].copy_from_slice(b"a-1");
        h[256..264].copy_from_slice(&(at as u64).to_be_bytes());
        h[4096..4096 + json.len()].copy_from_slice(json.as_bytes());
        let sum = Hash::Sha256.digest(&[&h[..size]]);
        h[CSUM][..sum.len()].copy_from_slice(&sum);
    }

    /// As cryptsetup: a header whose checksum does not match is not used, the other is; of two, the later.
    #[test]
    fn primary_and_secondary_headers() {
        let img = std::env::temp_dir().join(format!("psboot-luks-two-{}", std::process::id()));
        let two = |first: u64, second: u64, json2: &str, spoil: &dyn Fn(&mut Vec<u8>)| {
            let mut h = vec![0u8; 1 << 20];
            put_luks2(&mut h, 0, MAGIC, first, "{}");
            put_luks2(&mut h, 1 << 19, MAGIC2, second, json2);
            spoil(&mut h);
            fs::write(&img, h).unwrap();
            luks2(&File::open(&img).unwrap()).map(|(h, _)| (be(&h, 256, 8), be(&h, 16, 8)))
        };
        let none = &|_: &mut Vec<u8>| {};
        assert_eq!(two(1, 1, "{}", none), Some((0, 1)));
        assert_eq!(two(1, 2, "{}", none), Some((1 << 19, 2)));
        assert_eq!(two(2, 1, "{}", none), Some((0, 2)));
        assert_eq!(two(1, 2, "{", none), Some((0, 1)), "the later one's JSON does not parse");
        assert_eq!(two(2, 1, "{}", &|h| h[4096] = b' '), Some((1 << 19, 1)), "the first one's JSON changed");
        assert_eq!(two(2, 1, "{}", &|h| h[8] = 0xff), Some((1 << 19, 1)), "the first one's size changed");
        assert_eq!(two(1, 2, "{}", &|h| h[(1 << 19) + 16] = 9), Some((0, 1)), "the second one's seqid changed");
        assert_eq!(two(1, 1, "{}", &|h| h[256] = 1), Some((1 << 19, 1)), "the first one is elsewhere");
        assert_eq!(
            two(1, 1, "{}", &|h| [CSUM.start, (1 << 19) + CSUM.start].into_iter().for_each(|i| h[i] ^= 1)),
            None
        );
        fs::remove_file(&img).unwrap();
    }

    /// JSON that cryptsetup would not write: a field missing or of another type, a number that is no u64, keys
    /// that are no numbers, more nesting than there is stack for. An error or no keyslot, and nothing guessed.
    #[test]
    fn json() {
        let img = std::env::temp_dir().join(format!("psboot-luks-json-{}", std::process::id()));
        let read = |json: &str| {
            let mut h = vec![0u8; 1 << 20];
            put_luks2(&mut h, 0, MAGIC, 1, json);
            fs::write(&img, h).unwrap();
            Volume::read(&img)
        };
        let nest = |open: &str, close: &str, n: usize| format!("{}1{}", open.repeat(n), close.repeat(n));
        assert!(read(&nest("[", "]", 64)).is_some());
        for bad in [
            &nest("[", "]", 65),
            &nest("[", "]", 100_000),
            &nest("{\"a\":", "}", 100_000),
            "",
            "{",
            "{} x",
            "\"\\ud800\"",
        ] {
            assert!(read(bad).is_none(), "{:.20}", bad);
        }

        // What "any" makes of a keyslot of zeros is the volume key.
        let salt = Base64::encode_string(&[0; 32]);
        fs::write(&img, vec![0u8; 1 << 20]).unwrap();
        let f = File::open(&img).unwrap();
        let (mut k, mut d) = ([0u8; 64], [0u8; 32]);
        Hash::Sha256.pbkdf2(b"any", &[0; 32], 1, &mut k);
        let mk = material(&f, 32768, &k, "aes-xts-plain64", 64, 4000, Hash::Sha256).unwrap();
        Hash::Sha256.pbkdf2(&mk, &[0; 32], 1, &mut d);
        let header = HEADER.replace("SALT", &salt).replace("DIGEST", &Base64::encode_string(&d));
        for n in ["1e999", "-1e999", "1e-999"] {
            assert!(read(&header.replace("4000", n)).is_none(), "{n}");
        }
        let v = read(&header).unwrap();
        let f = File::open(&img).unwrap();
        let unlock = |j: &Json| unlock2(j, &f, b"any", 2048, &img);
        let params = |tweak: u64, off: u64, more: &str| {
            format!("aes-xts-plain64 {} {tweak} {} {off}{more}", hex(&mk), img.display())
        };
        let t = unlock(v.json.as_ref().unwrap()).unwrap().unwrap();
        assert_eq!((t.len, t.params), (2048, params(0, 0, "")));
        assert!(unlock2(v.json.as_ref().unwrap(), &f, b"other", 2048, &img).unwrap().is_none());
        let with = |at: &str, v: Option<&str>| {
            let mut j = Json::parse(&header).unwrap();
            set(&mut j, at, v);
            unlock(&j)
        };

        for (at, bad) in [
            ("keyslots", &[None, Some("[]"), Some("1")][..]),
            ("keyslots/0/area", &[None, Some(r#""x""#)]),
            ("keyslots/0/area/key_size", &[None, Some("true"), Some("null"), Some("-1"), Some("1.5"), Some("[64]")]),
            ("keyslots/0/area/key_size", &[Some("1e3"), Some(r#""x""#)]),
            ("keyslots/0/key_size", &[None, Some(r#""""#), Some("15"), Some("6.4e9"), Some("{}")]),
            ("keyslots/0/kdf", &[None, Some("[]")]),
            ("keyslots/0/kdf/type", &[None, Some("1"), Some(r#""scrypt""#)]),
            ("keyslots/0/kdf/hash", &[None, Some("256"), Some(r#""md5""#)]),
            ("keyslots/0/kdf/iterations", &[None, Some("0"), Some("-1"), Some("0.5"), Some("null"), Some(r#""x""#)]),
            ("keyslots/0/kdf/iterations", &[Some("1e300"), Some("4294967297")]),
            ("keyslots/0/kdf/salt", &[Some(r#""*""#)]),
            ("keyslots/0/af", &[None, Some("4000")]),
            ("keyslots/0/af/stripes", &[None, Some("3999"), Some("4000.5"), Some("true"), Some(r#""x""#)]),
            ("keyslots/0/af/hash", &[None, Some("1")]),
            ("keyslots/0/area/offset", &[None, Some("true"), Some("-32768"), Some("32768.5"), Some(r#""x""#)]),
            ("keyslots/0/area/offset", &[Some("9007199254740993"), Some("1e300"), Some(r#""18446744073709551616""#)]),
            ("keyslots/0/area/encryption", &[None, Some("1"), Some(r#""aes-cbc-essiv:sha256""#)]),
            ("digests/0/digest", &[None, Some("1"), Some(r#""""#), Some(r#""*""#)]),
            ("digests/0/iterations", &[None, Some("0"), Some("1.5"), Some(r#""x""#)]),
            ("digests/0/hash", &[None, Some("1")]),
            ("digests/0/salt", &[Some(r#""*""#)]),
            ("digests/0/segments", &[None, Some("[]"), Some("[0]"), Some(r#""0""#), Some(r#"["1"]"#)]),
            ("segments", &[None, Some("[]")]),
            ("segments/0", &[Some("null"), Some(r#""x""#)]),
            ("segments/0/offset", &[None, Some("true"), Some("-512"), Some("512.5"), Some(r#""x""#)]),
            ("segments/0/offset", &[Some("9007199254740993"), Some("1e300"), Some(r#""2097152""#)]),
            ("segments/0/size", &[None, Some("true"), Some("512.5"), Some("1e300"), Some(r#""x""#)]),
            ("segments/0/sector_size", &[Some("0"), Some("513"), Some("8192"), Some("-512"), Some("512.5")]),
            ("segments/0/sector_size", &[Some("true"), Some("null"), Some("1e300"), Some(r#""x""#)]),
            ("segments/0/iv_tweak", &[Some("true"), Some("null"), Some("-1"), Some("1.5"), Some(r#""x""#)]),
            ("segments/0/iv_tweak", &[Some("9007199254740993"), Some("1e300")]),
            ("segments/0/encryption", &[None, Some("1"), Some(r#""""#), Some(r#""aes-xts-plain64 0 /dev/sda 0""#)]),
        ] {
            for &bad in bad {
                assert!(with(at, bad).is_err(), "{at} {bad:?}");
            }
        }

        for (at, bad) in [
            ("keyslots", &[Some("{}")][..]),
            ("keyslots/0", &[Some("1"), Some("{}")]),
            ("keyslots/0/type", &[None, Some("1"), Some(r#""reencrypt""#)]),
            ("keyslots/0/priority", &[Some("0")]),
            ("keyslots/0/kdf/salt", &[None, Some("1")]),
            ("digests", &[None, Some("[]"), Some("{}")]),
            ("digests/0", &[Some("1")]),
            ("digests/0/keyslots", &[None, Some("[]"), Some("[0]"), Some(r#""0""#), Some(r#"["1"]"#)]),
            ("digests/0/salt", &[None, Some("1")]),
            ("digests/0/digest", &[Some(&format!("\"{salt}\""))]),
        ] {
            for &bad in bad {
                assert!(with(at, bad).unwrap().is_none(), "{at} {bad:?}");
            }
        }

        for (at, good, len, want) in [
            ("keyslots/0/priority", "2", 2048, params(0, 0, "")),
            ("keyslots/0/area/key_size", r#""64""#, 2048, params(0, 0, "")),
            ("keyslots/0/area/offset", "32768", 2048, params(0, 0, "")),
            ("segments/0/offset", r#""4096""#, 2040, params(0, 8, "")),
            ("segments/0/offset", "1048576", 0, params(0, 2048, "")),
            ("segments/0/size", r#""4096""#, 8, params(0, 0, "")),
            ("segments/0/size", "9007199254740991", (1 << 44) - 1, params(0, 0, "")),
            ("segments/0/size", r#""18446744073709551615""#, u64::MAX / 512, params(0, 0, "")),
            ("segments/0/sector_size", "512", 2048, params(0, 0, "")),
            ("segments/0/sector_size", "4096", 2048, params(0, 0, " 1 sector_size:4096")),
            ("segments/0/iv_tweak", r#""18446744073709551615""#, 2048, params(u64::MAX, 0, "")),
            ("segments/0/iv_tweak", "7", 2048, params(7, 0, "")),
        ] {
            let t = with(at, Some(good)).unwrap().expect(at);
            assert_eq!((t.len, t.params), (len, want), "{at} {good}");
        }

        // A keyslot or a segment is the one its digest names, whatever the name; of keyslots, the first 32.
        let named = |slot: &str, by: &str, more: usize| {
            let more: String = (0..more).map(|i| format!(r#""{i:02}": {{"type": "luks2"}}, "#)).collect();
            let h = header
                .replace(r#""keyslots": {"0""#, &format!(r#""keyslots": {{{more}"{slot}""#))
                .replace(r#""keyslots": ["0"]"#, &format!(r#""keyslots": ["{by}"]"#))
                .replace(r#""0": {"offset""#, r#""": {"offset""#)
                .replace(r#""segments": ["0"]"#, r#""segments": [""]"#);
            unlock(&Json::parse(&h).unwrap()).unwrap().is_some()
        };
        assert!(named("x", "x", 0) && named("-1", "-1", 0) && !named("x", "0", 0) && !named("0", "00", 0));
        assert!(named("x", "x", 31) && !named("x", "x", 32));
        fs::remove_file(&img).unwrap();
    }

    /// cryptsetup makes the volumes; their volume keys must match.
    #[test]
    #[ignore = "needs cryptsetup"]
    fn volume_keys() {
        let dir = std::env::temp_dir().join(format!("psboot-luks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pass = "psboot test";
        for (name, args) in [
            ("luks1", &["--type", "luks1", "--hash", "sha256"][..]),
            ("luks2-pbkdf2", &["--type", "luks2", "--pbkdf", "pbkdf2"][..]),
            ("luks2-argon2id", &["--type", "luks2", "--pbkdf", "argon2id", "--pbkdf-memory", "65536"][..]),
            ("luks2-argon2i-4k", &["--type", "luks2", "--pbkdf", "argon2i", "--sector-size", "4096"][..]),
        ] {
            let img = dir.join(name);
            File::create(&img).unwrap().set_len(32 << 20).unwrap();
            let fmt = |extra: &[&str]| {
                let mut c = Command::new("cryptsetup")
                    .args(["luksFormat", "-q", "--key-file", "-", "--iter-time", "100"])
                    .args(args)
                    .args(extra)
                    .arg(&img)
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                use std::io::Write;
                c.stdin.take().unwrap().write_all(pass.as_bytes()).unwrap();
                assert!(c.wait().unwrap().success(), "{name}");
            };
            fmt(&[]);
            let dump = Command::new("cryptsetup")
                .args(["luksDump", "--dump-volume-key", "-q", "--key-file", "-"])
                .arg(&img)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            let mut dump = dump;
            dump.stdin.take().unwrap().write_all(pass.as_bytes()).unwrap();
            let out = String::from_utf8(dump.wait_with_output().unwrap().stdout).unwrap();
            let key: String = out
                .split_once("Volume key:")
                .or_else(|| out.split_once("MK dump:"))
                .unwrap()
                .1
                .split_whitespace()
                .take_while(|w| w.len() == 2 && w.chars().all(|c| c.is_ascii_hexdigit()))
                .collect();
            let v = Volume::read(&img).unwrap();
            let f = File::open(&img).unwrap();
            let sectors = (32 << 20) / 512;
            let t = match &v.json {
                None => v.unlock1(&f, pass.as_bytes(), sectors),
                Some(j) => unlock2(j, &f, pass.as_bytes(), sectors, &img),
            }
            .unwrap()
            .expect(name);
            assert!(t.params.contains(&format!(" {key} ")), "{name}: {} vs {key}", t.params);
            if name.ends_with("4k") {
                assert!(t.params.ends_with(" 1 sector_size:4096"), "{}", t.params);
            }
            let wrong = match &v.json {
                None => v.unlock1(&f, b"wrong", sectors),
                Some(j) => unlock2(j, &f, b"wrong", sectors, &img),
            };
            assert!(wrong.unwrap().is_none(), "{name}");
            for (key, bad) in [("sector_size", r#""0""#), ("encryption", r#""aes-xts-plain64 0 /dev/sda 0""#)] {
                let Some(mut j) = Volume::read(&img).unwrap().json.filter(|_| name == "luks2-pbkdf2") else { continue };
                set(&mut j, &format!("segments/0/{key}"), Some(bad));
                assert!(unlock2(&j, &f, pass.as_bytes(), sectors, &img).is_err(), "{name}: {key}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
