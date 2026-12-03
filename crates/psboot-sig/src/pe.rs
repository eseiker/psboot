//! Authenticode: a PE file's signature, checked as the firmware checks what it starts under Secure Boot. psboot
//! hashes the image and reads the PKCS#7; the kernel checks the RSA signature, and that the signer's certificate
//! is one [`sig`] trusts or is signed by one, through the certificates that come with it. Only SHA-256 with RSA
//! PKCS#1 v1.5; no timestamps, no certificate's dates or uses.
use crate::{self as sig, Trust};
use sha2::{Digest, Sha256};
use std::io;

const SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 7, 2];
const INDIRECT_DATA: &[u8] = &[0x2b, 6, 1, 4, 1, 0x82, 0x37, 2, 1, 4];
const CONTENT_TYPE: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 3];
const MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 4];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, 1];
const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 1];
const SHA256_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 11];

const INT: u8 = 2;
const OCTETS: u8 = 4;
const OID: u8 = 6;
const SEQ: u8 = 0x30;
const SET: u8 = 0x31;

/// Whether a trusted Secure Boot key signed `pe`, all of it.
pub fn verify(pe: &[u8]) -> io::Result<()> {
    check(pe, sig::trust())
}

fn check(pe: &[u8], t: &Trust) -> io::Result<()> {
    let no = |why: &str| Err(io::Error::other(why));
    let Some((parts, table)) = layout(pe) else { return no("it is not signed") };
    let mut h = Sha256::new();
    parts.iter().for_each(|p| h.update(p));
    let image: [u8; 32] = h.finalize().into();
    if t.no.hashes.contains(&image) {
        return no("dbx revokes it");
    }
    // One signature is enough, unless another is revoked.
    match signatures(table).take(8).map(|s| signed(s, &image, t)).max() {
        Some(By::Trusted) => Ok(()),
        Some(By::Revoked) => no("dbx revokes its signer"),
        Some(By::Unknown) => no("no trusted Secure Boot key signed it"),
        Some(By::Forged) => no("its signature is not its certificate's"),
        Some(By::Other) => no("it is not what was signed"),
        Some(By::Unread) | None => no("its signature is not one psboot checks (SHA-256, RSA)"),
    }
}

/// What a PE file's signature covers, in the order hashed, and the certificate table, which ends the file.
fn layout(b: &[u8]) -> Option<(Vec<&[u8]>, &[u8])> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(b.get(i..i.checked_add(2)?)?.try_into().ok()?) as usize);
    let u32_at = |i: usize| Some(u32::from_le_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?) as usize);
    let pe = u32_at(0x3c)?;
    if b.get(..2)? != b"MZ" || b.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let opt = pe + 24;
    let table = opt + u16_at(pe + 20)?;
    let end = table + u16_at(pe + 6)? * 40;
    // The fifth data directory names the certificate table.
    let dir = opt
        + match u16_at(opt)? {
            0x10b => 128,
            0x20b => 144,
            _ => return None,
        };
    let (headers, at, size) = (u32_at(opt + 60)?, u32_at(dir)?, u32_at(dir + 4)?);
    // The section table is in the headers, and the holes in what is hashed are not in it.
    if u32_at(dir - 36)? < 5 || dir + 8 > table || end > headers || size == 0 || at.checked_add(size)? != b.len() {
        return None;
    }
    let (signed, certs) = b.split_at(at);
    let mut parts = vec![signed.get(..opt + 64)?, signed.get(opt + 68..dir)?, signed.get(dir + 8..headers)?];
    let sections: Option<Vec<_>> = (table..end).step_by(40).map(|s| Some((u32_at(s + 20)?, u32_at(s + 16)?))).collect();
    let mut sections = sections?;
    sections.sort_by_key(|s| s.0);
    let mut sum = headers;
    for (p, n) in sections.into_iter().filter(|s| s.1 > 0) {
        parts.push(signed.get(p..p.checked_add(n)?)?);
        sum = sum.checked_add(n)?;
    }
    parts.push(signed.get(sum..)?);
    Some((parts, certs))
}

/// The PKCS#7 signatures in a certificate table.
fn signatures(mut t: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        loop {
            let n = u32::from_le_bytes(t.get(..4)?.try_into().ok()?) as usize;
            let (kind, one) = (t.get(4..8)?, t.get(..n)?.get(8..)?);
            t = t.get(n.next_multiple_of(8)..).unwrap_or_default();
            if kind == [0, 2, 2, 0] {
                return Some(one);
            }
        }
    })
}

/// DER elements, one after another.
struct Der<'a>(&'a [u8]);

impl<'a> Der<'a> {
    /// The next one: its tag, its contents, all of it.
    fn next(&mut self) -> Option<(u8, &'a [u8], &'a [u8])> {
        let b = self.0;
        let (tag, first) = (*b.first()?, *b.get(1)? as usize);
        let (head, len) = match first & 0x7f {
            _ if first < 0x80 => (2, first),
            n @ 1..=4 => (2 + n, b.get(2..2 + n)?.iter().fold(0, |l, &x| l << 8 | x as usize)),
            _ => return None,
        };
        let all = b.get(..head.checked_add(len)?)?;
        self.0 = &b[all.len()..];
        Some((tag, &all[head..], all))
    }

    /// The contents of the next one, which has this tag.
    fn take(&mut self, tag: u8) -> Option<&'a [u8]> {
        self.next().filter(|e| e.0 == tag).map(|e| e.1)
    }

    /// Past the next one when it has this tag.
    fn skip(&mut self, tag: u8) {
        if self.0.first() == Some(&tag) {
            self.next();
        }
    }
}

/// A certificate's TBSCertificate.
pub(crate) fn tbs(cert: &[u8]) -> Option<&[u8]> {
    Der(Der(cert).take(SEQ)?).next().filter(|t| t.0 == SEQ).map(|t| t.2)
}

/// Whether a certificate has this issuer and serial number.
fn is(cert: &[u8], issuer: &[u8], serial: &[u8]) -> bool {
    let named = || {
        let mut t = Der(Der(tbs(cert)?).take(SEQ)?);
        t.skip(0xa0);
        let n = t.take(INT)?;
        t.take(SEQ)?;
        Some(n == serial && t.next()?.2 == issuer)
    };
    named().unwrap_or(false)
}

/// An Authenticode signature: PKCS#7 SignedData of an SpcIndirectDataContent.
struct Signature<'a> {
    /// The image's SHA-256 it is of.
    image: &'a [u8],
    certs: Vec<&'a [u8]>,
    issuer: &'a [u8],
    serial: &'a [u8],
    /// What the signer signed: the SHA-256 of the attributes, which name the content's.
    hash: [u8; 32],
    rsa: &'a [u8],
}

fn parse(p7: &[u8]) -> Option<Signature<'_>> {
    let mut info = Der(Der(p7).take(SEQ)?);
    if info.take(OID)? != SIGNED_DATA {
        return None;
    }
    let mut data = Der(Der(info.take(0xa0)?).take(SEQ)?);
    data.take(INT)?;
    data.take(SET)?;
    let mut content = Der(data.take(SEQ)?);
    if content.take(OID)? != INDIRECT_DATA {
        return None;
    }
    let spc = Der(content.take(0xa0)?).take(SEQ)?;
    let mut indirect = Der(spc);
    indirect.take(SEQ)?;
    let mut digest = Der(indirect.take(SEQ)?);
    if Der(digest.take(SEQ)?).take(OID)? != SHA256 {
        return None;
    }
    let image = digest.take(OCTETS)?;
    let mut certs = Der(if data.0.first() == Some(&0xa0) { data.take(0xa0)? } else { &[] });
    let certs = std::iter::from_fn(|| certs.next()).filter(|c| c.0 == SEQ).map(|c| c.2).take(16).collect();
    data.skip(0xa1);
    let mut signer = Der(Der(data.take(SET)?).take(SEQ)?);
    signer.take(INT)?;
    let mut by = Der(signer.take(SEQ)?);
    let (issuer, serial) = (by.next()?.2, by.take(INT)?);
    if Der(signer.take(SEQ)?).take(OID)? != SHA256 {
        return None;
    }
    let attrs = signer.next().filter(|a| a.0 == 0xa0)?;
    if ![RSA, SHA256_RSA].contains(&Der(signer.take(SEQ)?).take(OID)?) {
        return None;
    }
    let rsa = signer.take(OCTETS)?;
    let (mut kind, mut of, mut all) = (vec![], vec![], Der(attrs.1));
    while !all.0.is_empty() {
        let mut a = Der(all.take(SEQ)?);
        let (oid, mut values) = (a.take(OID)?, Der(a.take(SET)?));
        if oid == CONTENT_TYPE {
            kind.push(values.take(OID)?);
        } else if oid == MESSAGE_DIGEST {
            of.push(values.take(OCTETS)?);
        }
    }
    if kind != [INDIRECT_DATA] || of != [&Sha256::digest(spc)[..]] {
        return None;
    }
    // Signed as a SET, kept as [0].
    let hash = Sha256::new().chain_update([SET]).chain_update(&attrs.2[1..]).finalize().into();
    Some(Signature { image, certs, issuer, serial, hash, rsa })
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Debug)]
enum By {
    Unread,
    /// Of another image.
    Other,
    Forged,
    Unknown,
    Trusted,
    Revoked,
}

/// Who signed the image with this SHA-256, by one signature.
fn signed(p7: &[u8], image: &[u8; 32], t: &Trust) -> By {
    let Some(s) = parse(p7) else { return By::Unread };
    if s.image != image {
        return By::Other;
    }
    let Some(&cert) = s.certs.iter().find(|c| is(c, s.issuer, s.serial)) else { return By::Unread };
    if s.certs.iter().any(|c| t.no.revokes(c)) {
        return By::Revoked;
    }
    let alone = sig::keyring(None);
    if !sig::add_key(cert, &alone).is_some_and(|k| sig::pkey_verify(k, &s.hash, s.rsa)) {
        return By::Forged;
    }
    let chains = |anchors| {
        let (chain, mut left) = (sig::keyring(Some(anchors)), s.certs.clone());
        // The kernel takes a certificate once its issuer's is in.
        loop {
            let n = left.len();
            left.retain(|c| sig::add_key(c, &chain).is_none());
            if !left.contains(&cert) {
                return true;
            }
            if left.len() == n {
                return false;
            }
        }
    };
    if chains(&t.no_ring) {
        By::Revoked
    } else if t.certs.iter().any(|c| c == cert) || chains(&t.ring) {
        By::Trusted
    } else {
        By::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lists;

    /// A PE32+ of three sections with two of sbsign's signatures: one by a self-signed certificate, one by a
    /// certificate from an intermediate, which comes with it and is from ROOT.
    const SIGNED: &[u8] = include_bytes!("../test/signed.efi");
    const ROOT: &[u8] = include_bytes!("../test/root.der");
    /// As osslsigncode has it.
    const IMAGE: &str = "16a45e64620469ba8fb73fa139c39008a9e4d93e27685b7d42b9c0aede587d6c";

    fn image() -> [u8; 32] {
        let mut h = Sha256::new();
        layout(SIGNED).unwrap().0.iter().for_each(|p| h.update(p));
        h.finalize().into()
    }

    /// The certificates in signature `n`: its signer's first.
    fn certs(n: usize) -> Vec<Vec<u8>> {
        let table = layout(SIGNED).unwrap().1;
        parse(signatures(table).nth(n).unwrap()).unwrap().certs.iter().map(|c| c.to_vec()).collect()
    }

    /// SIGNED with only signature `n`.
    fn only(n: usize) -> Vec<u8> {
        let (at, table) = (SIGNED.len() - layout(SIGNED).unwrap().1.len(), layout(SIGNED).unwrap().1);
        let one = signatures(table).nth(n).unwrap();
        let mut b = SIGNED[..at].to_vec();
        b.extend(((one.len() + 8) as u32).to_le_bytes());
        b.extend([0, 2, 2, 0]);
        b.extend(one);
        b.resize(b.len().next_multiple_of(8), 0);
        let size = ((b.len() - at) as u32).to_le_bytes();
        b[0x58 + 148..0x58 + 152].copy_from_slice(&size);
        b
    }

    fn trust(ok: &[&[u8]], no: &[&[u8]]) -> Trust {
        let list = |c: &[&[u8]]| Lists { certs: c.iter().map(|c| c.to_vec()).collect(), ..Default::default() };
        Trust::new(list(ok), list(no))
    }

    fn why(pe: &[u8], t: &Trust) -> String {
        check(pe, t).err().map(|e| e.to_string()).unwrap_or_default()
    }

    /// Whether the kernel checks signatures here: it has keyrings, and for root, as a user's quota is 200 keys and
    /// the ones let go are counted for a while.
    fn kernel() -> bool {
        let ok = unsafe { libc::geteuid() } == 0 && sig::add_key(ROOT, &sig::keyring(None)).is_some();
        if !ok {
            eprintln!("skipped: the kernel's keyrings, as root");
        }
        ok
    }

    #[test]
    fn digest() {
        let hex: String = image().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, IMAGE);
        let (parts, table) = layout(SIGNED).unwrap();
        assert_eq!(parts.iter().map(|p| p.len()).sum::<usize>(), 0x800 - 12);
        let all: Vec<_> = signatures(table).map(|s| parse(s).unwrap()).collect();
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|s| s.image == image()));
        assert_eq!((all[0].certs.len(), all[1].certs.len()), (1, 2));
    }

    #[test]
    #[ignore = "needs root, for the kernel's keyrings"]
    fn signed_by_a_trusted_key() {
        if !kernel() {
            return;
        }
        let (db, chain) = (certs(0), certs(1));
        assert_eq!(why(SIGNED, &trust(&[&db[0]], &[])), "");
        assert_eq!(why(&only(0), &trust(&[&db[0]], &[])), "");
        // Through the intermediate; by the intermediate; by the signer's own.
        for anchor in [ROOT, &chain[1], &chain[0]] {
            assert_eq!(why(&only(1), &trust(&[anchor], &[])), "");
        }
        assert_eq!(why(&only(1), &trust(&[&db[0]], &[])), "no trusted Secure Boot key signed it");
        assert_eq!(why(&only(0), &trust(&[ROOT], &[])), "no trusted Secure Boot key signed it");
        assert_eq!(why(SIGNED, &trust(&[], &[])), "no trusted Secure Boot key signed it");
    }

    #[test]
    fn changed_after_signing() {
        let (t, kernel) = (trust(&[&certs(0)[0], ROOT], &[]), kernel());
        let at = SIGNED.len() - layout(SIGNED).unwrap().1.len();
        // All of it is signed but the checksum and where the certificate table is.
        for i in 0..at {
            let mut b = SIGNED.to_vec();
            b[i] ^= 1;
            let (checksum, dir) = ((0x58 + 64..0x58 + 68).contains(&i), (0x58 + 144..0x58 + 152).contains(&i));
            match why(&b, &t).as_str() {
                "it is not what was signed" => assert!(!checksum && !dir, "{i:#x}"),
                "it is not signed" => assert!(dir || i < 0x200, "{i:#x}"),
                e => assert!(checksum && (e.is_empty() || !kernel), "{i:#x}: {e}"),
            }
        }
        let mut b = SIGNED.to_vec();
        let cmdline = b.windows(6).position(|w| w == b"quiet ").unwrap();
        b[cmdline..cmdline + 6].copy_from_slice(b"debug ");
        assert_eq!(why(&b, &t), "it is not what was signed");
    }

    #[test]
    fn not_a_signature() {
        let t = trust(&[&certs(0)[0], ROOT], &[]);
        for n in 0..SIGNED.len() {
            assert_eq!(why(&SIGNED[..n], &t), "it is not signed", "{n:#x}");
        }
        // SHA-384 named for the digests.
        let mut b = only(0);
        let at = SIGNED.len() - layout(SIGNED).unwrap().1.len();
        let named: Vec<usize> = (at..b.len() - 9).filter(|&i| &b[i..i + 9] == SHA256).collect();
        assert_eq!(named.len(), 3);
        named.iter().for_each(|i| b[i + 8] = 2);
        assert_eq!(why(&b, &t), "its signature is not one psboot checks (SHA-256, RSA)");
        // The signed attributes name another content.
        let mut b = only(0);
        let of = (at..b.len()).find(|&i| b[i..].starts_with(MESSAGE_DIGEST)).unwrap();
        b[of + MESSAGE_DIGEST.len() + 6] ^= 1;
        assert_eq!(why(&b, &t), "its signature is not one psboot checks (SHA-256, RSA)");
        // Whatever a certificate table says.
        for (i, bit) in (at..SIGNED.len()).flat_map(|i| (0..8).map(move |bit| (i, bit))) {
            let mut b = SIGNED.to_vec();
            b[i] ^= 1 << bit;
            signatures(&b[at..]).for_each(|s| drop(parse(s)));
        }
    }

    #[test]
    #[ignore = "needs root, for the kernel's keyrings"]
    fn forged() {
        if !kernel() {
            return;
        }
        let t = trust(&[&certs(0)[0], ROOT], &[]);
        for n in [0, 1] {
            let good = only(n);
            assert_eq!(why(&good, &t), "");
            // A signed attribute, and the RSA signature.
            let rsa = parse(signatures(layout(&good).unwrap().1).next().unwrap()).unwrap().rsa;
            let of = good.windows(MESSAGE_DIGEST.len()).rposition(|w| w == MESSAGE_DIGEST).unwrap();
            for i in [of - 20, rsa.as_ptr() as usize - good.as_ptr() as usize + 100] {
                let mut b = good.clone();
                b[i] ^= 1;
                assert_eq!(why(&b, &t), "its signature is not its certificate's", "{n} {i:#x}");
            }
        }
        // The intermediate's certificate is not as its issuer signed it.
        let mut b = only(1);
        let (chain, db) = (certs(1), certs(0));
        let at = b.windows(chain[1].len()).position(|w| w == chain[1]).unwrap();
        assert_eq!(why(&b, &trust(&[&chain[1]], &[])), "");
        b[at + chain[1].len() - 1] ^= 1;
        assert_eq!(why(&b, &trust(&[ROOT], &[])), "no trusted Secure Boot key signed it");
        assert_eq!(why(&b, &trust(&[&db[0]], &[])), "no trusted Secure Boot key signed it");
    }

    #[test]
    #[ignore = "needs root, for the kernel's keyrings"]
    fn revoked() {
        if !kernel() {
            return;
        }
        let (db, chain) = (certs(0), certs(1));
        let mut t = trust(&[&db[0], ROOT], &[]);
        t.no.hashes.push(image());
        assert_eq!(why(SIGNED, &t), "dbx revokes it");
        // One signature's certificate, with another signature that is good.
        assert_eq!(why(SIGNED, &trust(&[&db[0], ROOT], &[&db[0]])), "dbx revokes its signer");
        assert_eq!(why(&only(1), &trust(&[&db[0], ROOT], &[&db[0]])), "");
        for no in [ROOT, &chain[1], &chain[0]] {
            assert_eq!(why(&only(1), &trust(&[ROOT], &[no])), "dbx revokes its signer");
        }
        assert_eq!(why(&only(0), &trust(&[&db[0]], &[&db[0]])), "dbx revokes its signer");
        // Named by the SHA-256 of its TBSCertificate.
        let mut t = trust(&[ROOT], &[]);
        t.no.tbs.push(Sha256::digest(tbs(&chain[1]).unwrap()).to_vec());
        assert_eq!(why(&only(1), &t), "dbx revokes its signer");
    }
}
