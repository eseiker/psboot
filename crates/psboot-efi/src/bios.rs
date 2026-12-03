//! A BIOS PC: the uefi plugin's shim on the disk, started by boot code in its
//! MBR (the shim's first 0x1b8 bytes, uefi/setup.S). U-Boot then boots the
//! ESP's EFI/BOOT/BOOTX64.EFI.
use psboot_blk::gpt;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

/// GPT's BIOS boot partition.
pub const BIOS_BOOT: &str = "21686148-6449-6e6f-744e-656564454649";
/// Where the MBR keeps the shim's first LBA.
const LBA: usize = 0x1b0;
/// The command line's sector in the shim (setup.S, cmdline).
const CMDLINE: usize = 5 * 512;

fn bad(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

/// Where the shim goes: the BIOS boot partition of a GPT disk, else the gap
/// between an MBR and its first partition. Its first LBA and sectors.
pub fn place(disk: &File) -> io::Result<(u64, u64)> {
    let mut mbr = [0; 512];
    disk.read_exact_at(&mut mbr, 0)?;
    if mbr[0x1c2] == 0xee {
        let e = gpt::table_at(disk, 1, 512).ok_or_else(|| bad("no GPT".into()))?;
        let p = e.iter().find(|e| e.kind == BIOS_BOOT).ok_or_else(|| bad("no BIOS boot partition".into()))?;
        return Ok((p.first_lba, p.last_lba + 1 - p.first_lba));
    }
    let first = (0..4)
        .map(|i| &mbr[0x1be + 16 * i..0x1ce + 16 * i])
        .filter(|p| p[4] != 0)
        .map(|p| u32::from_le_bytes([p[8], p[9], p[10], p[11]]) as u64)
        .min()
        .ok_or_else(|| bad("no partitions".into()))?;
    Ok((1, first.saturating_sub(1)))
}

/// Writes the shim to its place on the disk and its boot code to the MBR,
/// with cmdline as the kernel command line U-Boot gives psboot.efi.
/// Returns the shim's first LBA.
pub fn install(disk: &File, shim: &[u8], cmdline: &str) -> io::Result<u64> {
    if shim.len() < CMDLINE + 512 || shim[0x1fe..0x200] != [0x55, 0xaa] || shim[0x1f1] != 5 {
        return Err(bad("not a uboot-shim with MBR boot code".into()));
    }
    if cmdline.len() >= 512 {
        return Err(bad("the command line is longer than 511 bytes".into()));
    }
    let (lba, sectors) = place(disk)?;
    if (shim.len() as u64).div_ceil(512) > sectors {
        return Err(bad(format!("{} bytes of room for the shim's {}", sectors * 512, shim.len())));
    }
    let mut s = shim.to_vec();
    s[CMDLINE..CMDLINE + 512].fill(0);
    s[CMDLINE..CMDLINE + cmdline.len()].copy_from_slice(cmdline.as_bytes());
    s[LBA..LBA + 8].copy_from_slice(&lba.to_le_bytes());
    disk.write_all_at(&s, lba * 512)?;
    let mut mbr = [0; 512];
    disk.read_exact_at(&mut mbr, 0)?;
    mbr[..0x1b8].copy_from_slice(&s[..0x1b8]);
    mbr[0x1fe..].copy_from_slice(&[0x55, 0xaa]);
    disk.write_all_at(&mbr, 0)?;
    disk.sync_all()?;
    Ok(lba)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn disk(script: &str) -> (std::path::PathBuf, File) {
        let img = std::env::temp_dir().join(format!("psboot-bios-{}-{}.img", std::process::id(), script.len()));
        File::create(&img).unwrap().set_len(8 << 20).unwrap();
        let mut c = Command::new("sfdisk").args(["--quiet"]).arg(&img).stdin(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
        let f = File::options().read(true).write(true).open(&img).unwrap();
        (img, f)
    }

    fn shim(len: usize) -> Vec<u8> {
        let mut s: Vec<u8> = (0..len).map(|i| (i % 251) as u8 | 1).collect();
        s[0x1f1] = 5;
        s[0x1fe..0x200].copy_from_slice(&[0x55, 0xaa]);
        s
    }

    #[test]
    fn gpt_bios_boot() {
        let (img, f) = disk(&format!("label: gpt\nstart=2048, size=2048, type={BIOS_BOOT}\nstart=4096, type=uefi\n"));
        let s = shim(600 * 1024);
        assert_eq!(install(&f, &s, "console=ttyS0").unwrap(), 2048);
        let d = std::fs::read(&img).unwrap();
        let at = 2048 * 512;
        assert_eq!(d[..0x1b0], s[..0x1b0]);
        assert_eq!(d[LBA..LBA + 8], 2048u64.to_le_bytes());
        assert_eq!(d[0x1c2], 0xee, "the protective MBR's partition stays");
        assert_eq!(d[at + LBA..at + LBA + 8], 2048u64.to_le_bytes());
        assert_eq!(&d[at + CMDLINE..at + CMDLINE + 14], b"console=ttyS0\0");
        assert_eq!(d[at + CMDLINE + 512..at + s.len()], s[CMDLINE + 512..]);
        assert!(install(&f, &shim(2 << 20), "").is_err(), "bigger than the partition");
        std::fs::remove_file(img).unwrap();
    }

    #[test]
    fn mbr_gap() {
        let (img, f) = disk("label: dos\nstart=4096, type=c\n");
        assert_eq!(place(&f).unwrap(), (1, 4095));
        install(&f, &shim(100 * 1024), "").unwrap();
        let d = std::fs::read(&img).unwrap();
        assert_eq!(u32::from_le_bytes(d[0x1c6..0x1ca].try_into().unwrap()), 4096, "the partition table stays");
        assert_eq!(d[512 + CMDLINE], 0);
        std::fs::remove_file(img).unwrap();
    }

    #[test]
    fn no_place() {
        let (img, f) = disk(&format!("label: gpt\nstart=2048, type={}\n", gpt::ESP));
        assert!(install(&f, &shim(100 * 1024), "").is_err());
        std::fs::remove_file(img).unwrap();
    }
}
