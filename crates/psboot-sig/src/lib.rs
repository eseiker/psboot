//! Signed plugins: a `.psb` may end with an RSA (PKCS#1 v1.5, SHA-256) signature, made with a Secure Boot key
//! (`psboot-build sign`), of the 49 bytes `"psboot plugin v1\0"` followed by the SHA-256 of the bytes before it, so
//! that no signature the key made for anything else is one. Under lockdown psboot trusts the certificates in db and
//! the MOK list, minus those in dbx and MokListX, which also revoke a plugin by its SHA-256. The kernel checks the
//! signature: psboot puts the certificates in a keyring of its own, as the kernel's .platform one is not for userspace.
pub mod pe;
pub mod sbat;

use sha2::{Digest, Sha256, Sha384, Sha512};
use std::ffi::CString;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

const MAGIC: &[u8] = b"~psboot signature appended~\n";
const CONTEXT: &[u8] = b"psboot plugin v1\0";
const IMAGE_SECURITY_DATABASE: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";
const SHIM: &str = "605dab50-e046-4300-abb6-3dd810dd8b23";
const X509: [u8; 16] = *b"\xa1\x59\xc0\xa5\xe4\x94\xa7\x4a\x87\xb5\xab\x15\x5c\x2b\xf0\x72";
const SHA256: [u8; 16] = *b"\x26\x16\xc4\xc1\x4c\x50\x92\x40\xac\xa9\x41\xf9\x36\x93\x43\x28";
/// A certificate by the SHA-256, -384 or -512 of its TBSCertificate, and when it was revoked.
const X509_HASH: [[u8; 16]; 3] = [
    *b"\x92\xa4\xd2\x3b\xc0\x96\x79\x40\xb4\x20\xfc\xf9\x8e\xf1\x03\xed",
    *b"\x6e\x87\x76\x70\xc2\x80\xe6\x4e\xaa\xd2\x28\xb3\x49\xa6\x86\x5b",
    *b"\x63\xbf\x6d\x44\x02\x25\xda\x4c\xbc\xfa\x24\x65\xd2\xb0\xfe\x9d",
];

/// The signed bytes, and the signature when `b` ends with one.
pub fn split(b: &[u8]) -> (&[u8], Option<&[u8]>) {
    let Some((rest, n)) = b.strip_suffix(MAGIC).and_then(|r| r.split_last_chunk::<4>()) else { return (b, None) };
    let n = u32::from_be_bytes(*n) as usize;
    if n == 0 || n > rest.len() {
        return (b, None);
    }
    let (data, s) = rest.split_at(rest.len() - n);
    (data, Some(s))
}

/// `data` with `sig` after it.
pub fn append(data: &[u8], sig: &[u8]) -> Vec<u8> {
    [data, sig, &(sig.len() as u32).to_be_bytes(), MAGIC].concat()
}

/// What a plugin's signature signs for `data`.
pub fn message(data: &[u8]) -> Vec<u8> {
    message_of(&Sha256::digest(data).into())
}

fn message_of(hash: &[u8; 32]) -> Vec<u8> {
    [CONTEXT, hash].concat()
}

/// Whether a trusted Secure Boot key signed `data`.
pub fn verify(data: &[u8], sig: &[u8]) -> io::Result<()> {
    verify_by(data, sig, trust())
}

fn verify_by(data: &[u8], sig: &[u8], t: &Trust) -> io::Result<()> {
    let hash: [u8; 32] = Sha256::digest(data).into();
    let signed: [u8; 32] = Sha256::digest(message_of(&hash)).into();
    if t.no.hashes.contains(&hash) {
        return Err(io::Error::other("dbx revokes it"));
    }
    if t.keys.is_empty() {
        return Err(io::Error::other("no Secure Boot certificate to check its signature with"));
    }
    if t.keys.iter().any(|&k| pkey_verify(k, &signed, sig)) {
        Ok(())
    } else {
        Err(io::Error::other("no trusted Secure Boot key signed it"))
    }
}

pub(crate) struct Trust {
    keys: Vec<i32>,
    /// The certificates trusted, and a keyring of `keys`.
    pub certs: Vec<Vec<u8>>,
    pub ring: Ring,
    /// What dbx and MokListX revoke, and a keyring of their certificates.
    pub no: Lists,
    pub no_ring: Ring,
    /// shim's SbatLevelRT.
    pub sbat_level: Option<Vec<u8>>,
}

pub(crate) fn trust() -> &'static Trust {
    static TRUST: OnceLock<Trust> = OnceLock::new();
    TRUST.get_or_init(firmware)
}

fn firmware() -> Trust {
    psboot_core::efivarfs();
    let var = |name: &str, guid: &str| {
        let b = fs::read(psboot_core::efivar::path(&format!("{name}-{guid}"))).ok()?;
        Some((u32::from_le_bytes(*b.first_chunk()?), b[4..].to_vec()))
    };
    let db = |name: &str| var(name, IMAGE_SECURITY_DATABASE).map(|(_, b)| b);
    // shim hands its lists on in a config table; the variables are its copies.
    let mok = |name: &str| {
        let table = fs::read(Path::new("/sys/firmware/efi/mok-variables").join(name)).ok();
        table.or_else(|| shim_made(var(name, SHIM)?))
    };
    let mut ok = Lists::default();
    let mut no = Lists::default();
    for b in [db("db"), mok("MokListRT")].into_iter().flatten() {
        ok.read(&b);
    }
    for b in [db("dbx"), mok("MokListXRT")].into_iter().flatten() {
        no.read(&b);
    }
    Trust { sbat_level: mok("SbatLevelRT"), ..Trust::new(ok, no) }
}

/// A MOK list variable's data when shim made it: volatile. A non-volatile one came from elsewhere, such as a
/// disk's saved variables that U-Boot's UEFI was given.
fn shim_made((attr, data): (u32, Vec<u8>)) -> Option<Vec<u8>> {
    const NON_VOLATILE: u32 = 1;
    (attr & NON_VOLATILE == 0).then_some(data)
}

impl Trust {
    pub fn new(ok: Lists, no: Lists) -> Trust {
        let (ring, no_ring) = (keyring(None), keyring(None));
        let certs: Vec<Vec<u8>> = ok.certs.into_iter().filter(|c| !no.revokes(c)).collect();
        let keys = certs
            .iter()
            .filter_map(|c| {
                let k = add_key(c, &ring);
                if k.is_none() {
                    let e = io::Error::last_os_error();
                    psboot_core::log!("a Secure Boot certificate the kernel does not take: {e}");
                }
                k
            })
            .collect();
        // One the kernel does not take is still compared.
        for c in &no.certs {
            add_key(c, &no_ring);
        }
        Trust { keys, certs, ring, no, no_ring, sbat_level: None }
    }
}

#[derive(Default)]
pub(crate) struct Lists {
    pub certs: Vec<Vec<u8>>,
    pub hashes: Vec<[u8; 32]>,
    /// Certificates by a hash of their TBSCertificate.
    pub tbs: Vec<Vec<u8>>,
}

impl Lists {
    pub fn revokes(&self, cert: &[u8]) -> bool {
        let tbs = crate::pe::tbs(cert).unwrap_or_default();
        let named = |h: &Vec<u8>| match h.len() {
            32 => Sha256::digest(tbs)[..] == h[..],
            48 => Sha384::digest(tbs)[..] == h[..],
            _ => Sha512::digest(tbs)[..] == h[..],
        };
        self.certs.iter().any(|c| c == cert) || self.tbs.iter().any(named)
    }

    /// EFI_SIGNATURE_LISTs: X.509 certificates and SHA-256 hashes.
    fn read(&mut self, mut b: &[u8]) {
        let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        while b.len() >= 28 {
            let (kind, size, head, each) = (&b[..16], u32_at(b, 16), u32_at(b, 20), u32_at(b, 24));
            if size < 28 + head || size > b.len() || each <= 16 {
                return;
            }
            for s in b[28 + head..size].chunks_exact(each).map(|s| &s[16..]) {
                if kind == X509 {
                    self.certs.push(s.to_vec());
                } else if let (true, Ok(h)) = (kind == SHA256, s.try_into()) {
                    self.hashes.push(h);
                } else if X509_HASH.iter().any(|g| g == kind) && [48, 64, 80].contains(&s.len()) {
                    self.tbs.push(s[..s.len() - 16].to_vec());
                }
            }
            b = &b[size..];
        }
    }
}

const KEY_SPEC_PROCESS_KEYRING: i32 = -2;
const KEYCTL_UNLINK: i32 = 9;
const KEYCTL_PKEY_VERIFY: i32 = 28;
const KEYCTL_RESTRICT_KEYRING: i32 = 29;

/// A keyring of psboot's own, gone with this; 0 when the kernel made none, which takes no key.
pub(crate) struct Ring(i32);

impl Drop for Ring {
    fn drop(&mut self) {
        if self.0 > 0 {
            unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_UNLINK, self.0, KEY_SPEC_PROCESS_KEYRING) };
        }
    }
}

/// A new one. With `anchors`, it takes only certificates the kernel finds signed by a key in that one or in itself.
pub(crate) fn keyring(anchors: Option<&Ring>) -> Ring {
    static N: AtomicU32 = AtomicU32::new(0);
    // Another of the same name would take its place.
    let name = CString::new(format!("psboot-{}", N.fetch_add(1, Ordering::Relaxed))).unwrap_or_default();
    let none = std::ptr::null::<u8>();
    let k = unsafe {
        libc::syscall(libc::SYS_add_key, c"keyring".as_ptr(), name.as_ptr(), none, 0usize, KEY_SPEC_PROCESS_KEYRING)
    };
    let ring = Ring(k.max(0) as i32);
    if let Some(a) = anchors {
        let rule = CString::new(format!("key_or_keyring:{}:chain", a.0)).unwrap_or_default();
        let r = unsafe {
            libc::syscall(libc::SYS_keyctl, KEYCTL_RESTRICT_KEYRING, ring.0, c"asymmetric".as_ptr(), rule.as_ptr())
        };
        if r != 0 || a.0 <= 0 {
            return Ring(0);
        }
    }
    ring
}

pub(crate) fn add_key(der: &[u8], ring: &Ring) -> Option<i32> {
    if ring.0 <= 0 {
        return None;
    }
    let k = unsafe {
        libc::syscall(libc::SYS_add_key, c"asymmetric".as_ptr(), c"".as_ptr(), der.as_ptr(), der.len(), ring.0)
    };
    (k > 0).then_some(k as i32)
}

#[repr(C)]
struct PkeyParams {
    key_id: i32,
    in_len: u32,
    in2_len: u32,
    spare: [u32; 7],
}

pub(crate) fn pkey_verify(key: i32, hash: &[u8; 32], sig: &[u8]) -> bool {
    let p = PkeyParams { key_id: key, in_len: 32, in2_len: sig.len() as u32, spare: [0; 7] };
    let r = unsafe {
        libc::syscall(
            libc::SYS_keyctl,
            KEYCTL_PKEY_VERIFY,
            &p as *const PkeyParams,
            c"enc=pkcs1 hash=sha256".as_ptr(),
            hash.as_ptr(),
            sig.as_ptr(),
        )
    };
    r == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailer() {
        let b = append(b"cpio", b"sig");
        assert_eq!(split(&b), (&b"cpio"[..], Some(&b"sig"[..])));
        assert_eq!(split(b"cpio"), (&b"cpio"[..], None));
        let mut long = b"x".to_vec();
        long.extend(9u32.to_be_bytes());
        long.extend(MAGIC);
        assert_eq!(split(&long).1, None);
    }

    /// What `openssl` given `stdin` writes, run in `dir`.
    fn openssl(dir: &Path, args: &[&str], stdin: &[u8]) -> Vec<u8> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut c = Command::new("openssl");
        c.args(args).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut c = c.spawn().unwrap();
        c.stdin.take().unwrap().write_all(stdin).unwrap();
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success(), "openssl {args:?}");
        o.stdout
    }

    #[test]
    #[ignore = "needs root, for the kernel's keyrings, and openssl"]
    fn only_a_plugin_signature() {
        let dir = std::env::temp_dir().join(format!("psboot-sig-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let new = ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=psboot test", "-days", "1"];
        openssl(&dir, &[&new[..], &["-keyout", "key.pem", "-outform", "DER", "-out", "cert.der"]].concat(), b"");
        let cert = fs::read(dir.join("cert.der")).unwrap();
        let t = Trust::new(Lists { certs: vec![cert], ..Default::default() }, Lists::default());
        let sign = |b: &[u8]| openssl(&dir, &["dgst", "-sha256", "-sign", "key.pem"], b);
        let data = b"070701 a plugin";
        let (plugin, raw) = (sign(&message(data)), sign(data));
        fs::remove_dir_all(&dir).unwrap();
        if t.keys.is_empty() {
            eprintln!("skipped: the kernel's keyrings, as root");
            return;
        }
        assert!(verify_by(data, &plugin, &t).is_ok());
        assert!(verify_by(b"070701 another", &plugin, &t).is_err());
        // Signed as a plain SHA-256 of the same bytes, as for any other use of the key.
        assert!(verify_by(data, &raw, &t).is_err());
    }

    #[test]
    fn only_a_volatile_mok_list() {
        assert_eq!(shim_made((6, b"list".to_vec())).as_deref(), Some(&b"list"[..]));
        assert_eq!(shim_made((7, b"list".to_vec())), None);
    }

    #[test]
    fn signature_lists() {
        let list = |kind: [u8; 16], each: &[&[u8]]| {
            let size = 16 + each[0].len();
            let mut b = kind.to_vec();
            b.extend(((28 + size * each.len()) as u32).to_le_bytes());
            b.extend(0u32.to_le_bytes());
            b.extend((size as u32).to_le_bytes());
            for s in each {
                b.extend([7; 16]);
                b.extend(*s);
            }
            b
        };
        let mut l = Lists::default();
        let named = list(X509_HASH[0], &[&[&[3; 32][..], &[0; 16]].concat()]);
        l.read(&[list(X509, &[b"cert"]), list(SHA256, &[&[1; 32], &[2; 32]]), named, vec![0; 5]].concat());
        assert_eq!(l.certs, [b"cert"]);
        assert_eq!(l.hashes, [[1; 32], [2; 32]]);
        assert_eq!(l.tbs, [[3; 32]]);
    }
}
