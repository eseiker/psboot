//! LUKS1 and LUKS2 volumes opened read-only with a passphrase, as
//! `cryptsetup open --readonly` would; the passphrases go on to the entry's
//! initrd so that systemd-cryptsetup does not ask again.
use crate::cpio::{self, Entry};
use crate::dm;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use base64ct::{Base64, Encoding};
use psboot_blk::root::{Disks, Sysfs};
use serde_json::Value;
use sha2::Digest;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAGIC: &[u8] = b"LUKS\xba\xbe";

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
fn material(f: &File, at: u64, key: &[u8], cipher: &str, len: usize, stripes: usize, h: Hash) -> io::Result<Vec<u8>> {
    if cipher != "aes-xts-plain64" {
        return Err(io::Error::other(format!("keyslot cipher {cipher} is not supported")));
    }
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
    json: Option<Value>,
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or_default()).trim().to_string()
}

fn be(b: &[u8], at: usize, n: usize) -> u64 {
    b[at..at + n].iter().fold(0, |a, &x| a << 8 | x as u64)
}

impl Volume {
    pub fn read(dev: &Path) -> Option<Volume> {
        let f = File::open(dev).ok()?;
        let mut hdr = vec![0u8; 4096];
        f.read_exact_at(&mut hdr, 0).ok()?;
        if &hdr[..6] != MAGIC {
            return None;
        }
        let (json, label) = match be(&hdr, 6, 2) {
            1 => (None, String::new()),
            2 => {
                let size = be(&hdr, 8, 8) as usize;
                let mut j = vec![0u8; size.checked_sub(4096).filter(|&n| n < 4 << 20)?];
                f.read_exact_at(&mut j, 4096).ok()?;
                (Some(serde_json::from_str(&text(&j)).ok()?), text(&hdr[24..72]))
            }
            _ => return None,
        };
        Some(Volume { dev: dev.into(), uuid: text(&hdr[168..208]), label, hdr, json })
    }

    /// The name systemd-cryptsetup gives it from rd.luks.uuid=.
    pub fn name(&self) -> String {
        format!("luks-{}", self.uuid)
    }

    pub fn is_open(&self) -> bool {
        dm::find(&self.name()).is_some()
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
        let (payload, len) = (be(h, 104, 4), be(h, 108, 4) as usize);
        for s in h[208..208 + 8 * 48].chunks_exact(48) {
            if be(s, 0, 4) != 0x00ac_71f3 {
                continue;
            }
            let mut k = vec![0u8; len];
            hash.pbkdf2(pass, &s[8..40], be(s, 4, 4) as u32, &mut k);
            let mk = material(f, be(s, 40, 4) * 512, &k, &cipher, len, be(s, 44, 4) as usize, hash)?;
            let mut d = [0u8; 20];
            hash.pbkdf2(&mk, &h[132..164], be(h, 164, 4) as u32, &mut d);
            if d == h[112..132] {
                let params = format!("{cipher} {} 0 {} {payload}", hex(&mk), self.dev.display());
                return Ok(Some(dm::Target { start: 0, len: sectors - payload, kind: "crypt", params }));
            }
        }
        Ok(None)
    }

    /// Opens it read-only; false for a wrong passphrase.
    pub fn open(&self, pass: &[u8]) -> io::Result<bool> {
        let Some(t) = self.unlock(pass)? else { return Ok(false) };
        let dev = dm::create(&self.name(), &[t])?;
        crate::log!("{} is open as {}", self.dev.display(), dev.display());
        KEYS.lock().unwrap().push((self.name(), self.dev.clone(), pass.to_vec()));
        Ok(true)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unlock2(j: &Value, f: &File, pass: &[u8], sectors: u64, dev: &Path) -> io::Result<Option<dm::Target>> {
    let bad = |what: &str| io::Error::other(format!("LUKS2 header: {what}"));
    let num = |v: &Value| v.as_u64().or_else(|| v.as_str()?.parse().ok());
    let b64 = |v: &Value| Base64::decode_vec(v.as_str().unwrap_or_default()).map_err(|_| bad("base64"));
    let slots = j["keyslots"].as_object().ok_or_else(|| bad("keyslots"))?;
    for (id, s) in slots {
        // Priority 0: only when asked for by number.
        if s["type"] != "luks2" || s["priority"].as_u64() == Some(0) {
            continue;
        }
        let Some(digest) = j["digests"].as_object().and_then(|d| {
            d.values().find(|d| d["keyslots"].as_array().is_some_and(|k| k.iter().any(|k| k == id.as_str())))
        }) else {
            continue;
        };
        let (area, kdf, af) = (&s["area"], &s["kdf"], &s["af"]);
        let mut k = vec![0u8; num(&area["key_size"]).ok_or_else(|| bad("key_size"))? as usize];
        let salt = b64(&kdf["salt"])?;
        match kdf["type"].as_str().unwrap_or_default() {
            "pbkdf2" => {
                let rounds = num(&kdf["iterations"]).ok_or_else(|| bad("iterations"))? as u32;
                Hash::named(kdf["hash"].as_str().unwrap_or_default())?.pbkdf2(pass, &salt, rounds, &mut k)
            }
            t @ ("argon2i" | "argon2id") => {
                let algo = if t == "argon2i" { argon2::Algorithm::Argon2i } else { argon2::Algorithm::Argon2id };
                let n = |k: &str| num(&kdf[k]).ok_or_else(|| bad(k)).map(|v| v as u32);
                let params = argon2::Params::new(n("memory")?, n("time")?, n("cpus")?, Some(k.len()))
                    .map_err(|e| bad(&e.to_string()))?;
                argon2::Argon2::new(algo, argon2::Version::V0x13, params)
                    .hash_password_into(pass, &salt, &mut k)
                    .map_err(|e| bad(&e.to_string()))?;
            }
            t => return Err(bad(&format!("KDF {t} is not supported"))),
        }
        let len = num(&s["key_size"]).ok_or_else(|| bad("key_size"))? as usize;
        let stripes = num(&af["stripes"]).ok_or_else(|| bad("stripes"))? as usize;
        let at = num(&area["offset"]).ok_or_else(|| bad("area offset"))?;
        let cipher = area["encryption"].as_str().unwrap_or_default();
        let mk = material(f, at, &k, cipher, len, stripes, Hash::named(af["hash"].as_str().unwrap_or_default())?)?;
        let want = b64(&digest["digest"])?;
        let mut d = vec![0u8; want.len()];
        let rounds = num(&digest["iterations"]).ok_or_else(|| bad("digest iterations"))? as u32;
        Hash::named(digest["hash"].as_str().unwrap_or_default())?.pbkdf2(&mk, &b64(&digest["salt"])?, rounds, &mut d);
        if d != want {
            continue;
        }
        let seg = digest["segments"]
            .as_array()
            .and_then(|s| s.first()?.as_str())
            .and_then(|id| j["segments"].get(id))
            .ok_or_else(|| bad("segment"))?;
        let off = num(&seg["offset"]).ok_or_else(|| bad("segment offset"))? / 512;
        let sector = num(&seg["sector_size"]).unwrap_or(512);
        let len = match seg["size"].as_str() {
            Some("dynamic") => (sectors - off) / (sector / 512) * (sector / 512),
            _ => num(&seg["size"]).ok_or_else(|| bad("segment size"))? / 512,
        };
        let mut params = format!(
            "{} {} {} {} {off}",
            seg["encryption"].as_str().unwrap_or_default(),
            hex(&mk),
            num(&seg["iv_tweak"]).unwrap_or(0),
            dev.display()
        );
        if sector != 512 {
            params += &format!(" 1 sector_size:{sector}");
        }
        return Ok(Some(dm::Target { start: 0, len, kind: "crypt", params }));
    }
    Ok(None)
}

/// Every LUKS volume not open yet.
pub fn locked() -> Vec<Volume> {
    Sysfs.devices().iter().filter_map(|d| Volume::read(d)).filter(|v| !v.is_open()).collect()
}

/// Passphrases that opened volumes: the volume's name, its device, the passphrase.
static KEYS: Mutex<Vec<(String, PathBuf, Vec<u8>)>> = Mutex::new(vec![]);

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
    let keys: Vec<_> = keys.iter().filter(|(_, d, _)| disks(d, sys).iter().any(|x| on.contains(x))).collect();
    if keys.is_empty() {
        return Ok(initrd.into());
    }
    let mut b = fs::read(initrd)?;
    b.resize(b.len().next_multiple_of(4), 0);
    let names: Vec<String> = keys.iter().map(|(n, ..)| format!("etc/cryptsetup-keys.d/{n}.key")).collect();
    let dirs = [Entry::new("etc", cpio::DIR | 0o755, &[]), Entry::new("etc/cryptsetup-keys.d", cpio::DIR | 0o700, &[])];
    b.extend(cpio::write(
        dirs.into_iter().chain(names.iter().zip(keys.iter()).map(|(n, (.., k))| Entry::new(n, cpio::FILE | 0o400, k))),
    ));
    let out = PathBuf::from("/tmp/psboot-initrd");
    fs::create_dir_all("/tmp")?;
    fs::write(&out, b)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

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
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
