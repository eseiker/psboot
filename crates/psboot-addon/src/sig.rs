//! Signed addons: a `.psb` may end with an RSA (PKCS#1 v1.5, SHA-256) signature of the bytes before it, made with a
//! Secure Boot key (`psboot-build sign`). Under lockdown psboot trusts the certificates in db and the MOK list, minus
//! those in dbx and MokListX, which also revoke an addon by its SHA-256. The kernel checks the signature: psboot
//! puts the certificates in a keyring of its own, as the kernel's .platform one is not for userspace.
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

const MAGIC: &[u8] = b"~psboot signature appended~\n";
const EFI_GLOBAL_DB: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";
const SHIM: &str = "605dab50-e046-4300-abb6-3dd810dd8b23";
const X509: [u8; 16] = *b"\xa1\x59\xc0\xa5\xe4\x94\xa7\x4a\x87\xb5\xab\x15\x5c\x2b\xf0\x72";
const SHA256: [u8; 16] = *b"\x26\x16\xc4\xc1\x4c\x50\x92\x40\xac\xa9\x41\xf9\x36\x93\x43\x28";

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

/// Whether a trusted Secure Boot key signed `data`.
pub fn verify(data: &[u8], sig: &[u8]) -> io::Result<()> {
    let hash: [u8; 32] = Sha256::digest(data).into();
    let t = TRUST.get_or_init(trust);
    if t.revoked.contains(&hash) {
        return Err(io::Error::other("dbx revokes it"));
    }
    if t.keys.is_empty() {
        return Err(io::Error::other("no Secure Boot certificate to check its signature with"));
    }
    if t.keys.iter().any(|&k| pkey_verify(k, &hash, sig)) {
        Ok(())
    } else {
        Err(io::Error::other("no trusted Secure Boot key signed it"))
    }
}

struct Trust {
    keys: Vec<i32>,
    revoked: Vec<[u8; 32]>,
}

static TRUST: OnceLock<Trust> = OnceLock::new();

fn trust() -> Trust {
    psboot_core::efivarfs();
    let var = |name: &str, guid: &str| {
        let b = fs::read(Path::new("/sys/firmware/efi/efivars").join(format!("{name}-{guid}"))).ok()?;
        b.get(4..).map(<[u8]>::to_vec)
    };
    // shim hands its lists on in a config table; the variables are its copies.
    let mok = |name: &str| fs::read(Path::new("/sys/firmware/efi/mok-variables").join(name)).ok();
    let mut ok = Lists::default();
    let mut no = Lists::default();
    for b in [var("db", EFI_GLOBAL_DB), mok("MokListRT").or_else(|| var("MokListRT", SHIM))].into_iter().flatten() {
        ok.read(&b);
    }
    for b in [var("dbx", EFI_GLOBAL_DB), mok("MokListXRT").or_else(|| var("MokListXRT", SHIM))].into_iter().flatten() {
        no.read(&b);
    }
    let keys = ok
        .certs
        .iter()
        .filter(|c| !no.certs.contains(c))
        .filter_map(|c| {
            let k = add_key(c);
            if k.is_none() {
                psboot_core::log!("a Secure Boot certificate the kernel does not take: {}", io::Error::last_os_error());
            }
            k
        })
        .collect();
    Trust { keys, revoked: no.hashes }
}

#[derive(Default)]
struct Lists {
    certs: Vec<Vec<u8>>,
    hashes: Vec<[u8; 32]>,
}

impl Lists {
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
                }
            }
            b = &b[size..];
        }
    }
}

const KEY_SPEC_PROCESS_KEYRING: i32 = -2;
const KEYCTL_PKEY_VERIFY: i32 = 28;

fn add_key(der: &[u8]) -> Option<i32> {
    let k = unsafe {
        libc::syscall(
            libc::SYS_add_key,
            c"asymmetric".as_ptr(),
            c"".as_ptr(),
            der.as_ptr(),
            der.len(),
            KEY_SPEC_PROCESS_KEYRING,
        )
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

fn pkey_verify(key: i32, hash: &[u8; 32], sig: &[u8]) -> bool {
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
        l.read(&[list(X509, &[b"cert"]), list(SHA256, &[&[1; 32], &[2; 32]]), vec![0; 5]].concat());
        assert_eq!(l.certs, [b"cert"]);
        assert_eq!(l.hashes, [[1; 32], [2; 32]]);
    }
}
