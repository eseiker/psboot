//! Kernels kexec_file_load cannot take as they are: arm64's takes a plain
//! Image, not Image.gz (Debian, Ubuntu) or an EFI zboot image (Fedora).
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// `kernel`, else its Image unpacked to `dir`.
pub fn plain(kernel: &Path, dir: &Path) -> io::Result<PathBuf> {
    // A file and what it unpacks to: no more than there is room for.
    let room = crate::room();
    let mut head = [0u8; 32];
    let n = crate::open_file(kernel, 0)?.read(&mut head)?;
    let head = &head[..n];
    let gzip = head.starts_with(&[0x1f, 0x8b]);
    let zboot = head.len() == 32 && head.starts_with(b"MZ") && &head[4..8] == b"zimg";
    if !(gzip || zboot) {
        return Ok(kernel.to_path_buf());
    }
    let all = crate::read_all(crate::open_file(kernel, 0)?, room)?;
    let (data, kind) = if gzip {
        (&all[..], "gzip".to_string())
    } else {
        // The zboot header: payload offset and size, then the compression.
        let u = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap()) as usize;
        let (at, len) = (u(8), u(12));
        let data = all.get(at..at + len).ok_or_else(|| io::Error::other("zboot payload past the end"))?;
        (data, String::from_utf8_lossy(&head[24..32]).trim_end_matches('\0').to_string())
    };
    let out = match kind.as_str() {
        "gzip" => crate::read_all(flate2::read::MultiGzDecoder::new(data), room)?,
        k if k.starts_with("zstd") => crate::unzstd(data, room)?,
        k => return Err(io::Error::other(format!("{}: {k} compression", kernel.display()))),
    };
    fs::create_dir_all(dir)?;
    let p = dir.join("Image");
    fs::write(&p, out)?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn unpack() {
        let dir = std::env::temp_dir().join(format!("psboot-image-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        gz.write_all(b"ARM64 IMAGE").unwrap();
        let gz = gz.finish().unwrap();
        fs::write(dir.join("vmlinuz"), &gz).unwrap();
        assert_eq!(fs::read(plain(&dir.join("vmlinuz"), &dir.join("a")).unwrap()).unwrap(), b"ARM64 IMAGE");
        // zboot: the gzip data, then its size (which the header leaves out).
        let mut z = vec![0u8; 64];
        z[..2].copy_from_slice(b"MZ");
        z[4..8].copy_from_slice(b"zimg");
        z[8..12].copy_from_slice(&64u32.to_le_bytes());
        z[12..16].copy_from_slice(&(gz.len() as u32).to_le_bytes());
        z[24..28].copy_from_slice(b"gzip");
        z.extend(&gz);
        z.extend(11u32.to_le_bytes());
        fs::write(dir.join("zboot"), &z).unwrap();
        assert_eq!(fs::read(plain(&dir.join("zboot"), &dir.join("b")).unwrap()).unwrap(), b"ARM64 IMAGE");
        // zstd, in two frames.
        let frame = |b: &[u8]| ruzstd::encoding::compress_to_vec(b, ruzstd::encoding::CompressionLevel::Fastest);
        let zstd = [frame(b"ARM64 "), frame(b"IMAGE")].concat();
        z.truncate(64);
        z[12..16].copy_from_slice(&(zstd.len() as u32).to_le_bytes());
        z[24..32].copy_from_slice(b"zstd\0\0\0\0");
        z.extend(&zstd);
        z.extend(11u32.to_le_bytes());
        fs::write(dir.join("zboot"), &z).unwrap();
        assert_eq!(fs::read(plain(&dir.join("zboot"), &dir.join("d")).unwrap()).unwrap(), b"ARM64 IMAGE");
        assert!(crate::unzstd(&zstd, 10).is_err() && crate::unzstd(&z[64..], 11).is_err());
        let skipped = [&[0x50, 0x2a, 0x4d, 0x18, 3, 0, 0, 0][..], b"abc", &zstd].concat();
        assert_eq!(crate::unzstd(&skipped, 11).unwrap(), b"ARM64 IMAGE");
        fs::write(dir.join("bzImage"), b"MZ\0\0HdrS").unwrap();
        assert_eq!(plain(&dir.join("bzImage"), &dir.join("c")).unwrap(), dir.join("bzImage"));
        fs::remove_dir_all(dir).unwrap();
    }
}
