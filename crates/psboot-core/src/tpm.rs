//! The machine's TPM 2.0, through the kernel's driver: its PCRs extended, in every bank it has active, as
//! systemd's boot loader and stub extend them.
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::OnceLock;

const DEVICES: [&str; 2] = ["/dev/tpmrm0", "/dev/tpm0"];
/// The largest response a TPM gives (TPM_BUFSIZE).
const RESPONSE_MAX: usize = 4096;
/// How much of what is measured is read at a time.
const CHUNK: usize = 1 << 20;

/// The kernel's PCRs systemd measures into (tpm2-pcr.h).
pub const PLATFORM_CONFIG: u32 = 1;
pub const BOOT_LOADER_CONFIG: u32 = 5;
pub const KERNEL_BOOT: u32 = 11;
pub const KERNEL_CONFIG: u32 = 12;
pub const SYSEXTS: u32 = 13;

pub fn there() -> bool {
    DEVICES.iter().any(|d| Path::new(d).exists())
}

/// A command's response, when it succeeded.
fn command(cmd: &[u8]) -> io::Result<Vec<u8>> {
    let mut f = DEVICES
        .iter()
        .find_map(|d| File::options().read(true).write(true).open(d).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no TPM"))?;
    f.write_all(cmd)?;
    let mut r = vec![0; RESPONSE_MAX];
    let n = f.read(&mut r)?;
    r.truncate(n);
    match r.get(6..10).map(|c| u32::from_be_bytes(c.try_into().unwrap())) {
        Some(0) => Ok(r),
        Some(rc) => Err(io::Error::other(format!("TPM error {rc:#x}"))),
        None => Err(io::Error::other("short TPM response")),
    }
}

/// A command: its tag, code and parameters, with its size.
fn make(tag: u16, code: u32, body: &[u8]) -> Vec<u8> {
    let size = (10 + body.len()) as u32;
    [&tag.to_be_bytes()[..], &size.to_be_bytes(), &code.to_be_bytes(), body].concat()
}

/// The hash algorithms of the PCR banks with any PCR allocated (TPM2_GetCapability, TPM_CAP_PCRS).
fn banks() -> io::Result<Vec<u16>> {
    let body = [5u32.to_be_bytes(), 0u32.to_be_bytes(), 1u32.to_be_bytes()].concat();
    let r = command(&make(0x8001, 0x17a, &body))?;
    // moreData, the capability, then TPML_PCR_SELECTION: a count, each a hash, a select size and the bits.
    let bad = || io::Error::other("bad TPM2_GetCapability response");
    let count = u32::from_be_bytes(r.get(15..19).ok_or_else(bad)?.try_into().unwrap());
    let (mut at, mut v) = (19, vec![]);
    for _ in 0..count {
        let alg = u16::from_be_bytes(r.get(at..at + 2).ok_or_else(bad)?.try_into().unwrap());
        let n = *r.get(at + 2).ok_or_else(bad)? as usize;
        if r.get(at + 3..at + 3 + n).ok_or_else(bad)?.iter().any(|&b| b != 0) {
            v.push(alg);
        }
        at += 3 + n;
    }
    Ok(v)
}

/// A digest being made, of one of the hashes PCR banks have.
enum Hash {
    Sha1(Sha1),
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
}

impl Hash {
    fn new(alg: u16) -> Option<Hash> {
        Some(match alg {
            0x04 => Hash::Sha1(Sha1::new()),
            0x0b => Hash::Sha256(Sha256::new()),
            0x0c => Hash::Sha384(Sha384::new()),
            0x0d => Hash::Sha512(Sha512::new()),
            _ => return None,
        })
    }

    fn update(&mut self, b: &[u8]) {
        match self {
            Hash::Sha1(h) => h.update(b),
            Hash::Sha256(h) => h.update(b),
            Hash::Sha384(h) => h.update(b),
            Hash::Sha512(h) => h.update(b),
        }
    }

    fn done(self) -> Vec<u8> {
        match self {
            Hash::Sha1(h) => h.finalize().to_vec(),
            Hash::Sha256(h) => h.finalize().to_vec(),
            Hash::Sha384(h) => h.finalize().to_vec(),
            Hash::Sha512(h) => h.finalize().to_vec(),
        }
    }
}

/// Extends PCR `pcr` with `data`'s digest in each active bank (TPM2_PCR_Extend); not at all when a bank's hash is
/// one psboot does not have.
pub fn extend(pcr: u32, data: &[u8]) -> io::Result<()> {
    extend_from(pcr, data)
}

/// [`extend`] with what `r` gives.
pub fn extend_from(pcr: u32, mut r: impl Read) -> io::Result<()> {
    static BANKS: OnceLock<Result<Vec<u16>, String>> = OnceLock::new();
    let banks =
        BANKS.get_or_init(|| banks().map_err(|e| e.to_string())).as_ref().map_err(|e| io::Error::other(e.clone()))?;
    let mut hashes = banks
        .iter()
        .map(|&alg| {
            Hash::new(alg).map(|h| (alg, h)).ok_or_else(|| io::Error::other(format!("a PCR bank of hash {alg:#x}")))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut buf = vec![0; CHUNK];
    loop {
        match r.read(&mut buf)? {
            0 => break,
            n => hashes.iter_mut().for_each(|(_, h)| h.update(&buf[..n])),
        }
    }
    let mut digests = (hashes.len() as u32).to_be_bytes().to_vec();
    for (alg, h) in hashes {
        digests.extend(alg.to_be_bytes());
        digests.extend(h.done());
    }
    // The PCR, then a password session of an empty password (TPM_RS_PW).
    let auth = [&0x4000_0009u32.to_be_bytes()[..], &[0, 0, 0, 0, 0]].concat();
    let body = [&pcr.to_be_bytes()[..], &(auth.len() as u32).to_be_bytes(), &auth, &digests].concat();
    command(&make(0x8002, 0x182, &body)).map(|_| ())
}

#[cfg(test)]
mod tests {
    #[test]
    fn commands() {
        let c = super::make(0x8001, 0x17a, &[0, 0, 0, 5]);
        assert_eq!(c, [0x80, 1, 0, 0, 0, 14, 0, 0, 1, 0x7a, 0, 0, 0, 5]);
        let mut h = super::Hash::new(0x0b).unwrap();
        h.update(b"");
        assert_eq!(h.done()[..2], [0xe3, 0xb0]);
    }
}
