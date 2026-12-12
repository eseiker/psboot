//! uboot-shim as a bzImage (uefi/build.sh): setup.S's boot sector and setup, its header's sizes filled in, then
//! the shim.

/// In the header (Documentation/arch/x86/boot.rst).
const SETUP_SECTS: usize = 0x1f1;
const SYSSIZE: usize = 0x1f4;
const INIT_SIZE: usize = 0x260;
/// The MBR reads the first 16 sectors: the boot sector and setup.
const MBR_SECTORS: usize = 16;

/// `end`: the shim's _end, all the memory it uses from where it is loaded.
pub fn image(setup: &[u8], shim: &[u8], end: u64) -> Result<Vec<u8>, String> {
    let sects = *setup.get(SETUP_SECTS).ok_or("setup: shorter than its header")? as usize;
    if setup.len() != (sects + 1) * 512 {
        return Err("setup: size does not match setup_sects".into());
    }
    if sects >= MBR_SECTORS {
        return Err("setup: more than the MBR reads".into());
    }
    if setup.len() < INIT_SIZE + 4 {
        return Err("setup: shorter than its header".into());
    }
    let syssize = u32::try_from(shim.len().div_ceil(16)).map_err(|_| "shim: too big for syssize")?;
    let init_size = u32::try_from(end.next_multiple_of(0x1000)).map_err(|_| "shim: too big for init_size")?;
    let mut out = [setup, shim].concat();
    out[SYSSIZE..SYSSIZE + 4].copy_from_slice(&syssize.to_le_bytes());
    out[INIT_SIZE..INIT_SIZE + 4].copy_from_slice(&init_size.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(sects: u8) -> Vec<u8> {
        let mut s = vec![0xaa; (sects as usize + 1) * 512];
        s[SETUP_SECTS] = sects;
        s
    }

    #[test]
    fn sizes_in_the_header() {
        let (s, shim) = (setup(3), [0x55; 33]);
        let out = image(&s, &shim, 0x5432).unwrap();
        assert_eq!(out.len(), s.len() + shim.len());
        assert_eq!(out[SYSSIZE..SYSSIZE + 4], 3u32.to_le_bytes());
        assert_eq!(out[INIT_SIZE..INIT_SIZE + 4], 0x6000u32.to_le_bytes());
        assert_eq!(out[s.len()..], shim);
        let mut rest = out[..s.len()].to_vec();
        rest[SYSSIZE..SYSSIZE + 4].fill(0xaa);
        rest[INIT_SIZE..INIT_SIZE + 4].fill(0xaa);
        assert_eq!(rest, s);
        assert_eq!(image(&s, &[], 0x6000).unwrap()[INIT_SIZE..INIT_SIZE + 4], 0x6000u32.to_le_bytes());
    }

    #[test]
    fn setup_that_does_not_fit() {
        let mut short = setup(3);
        short.pop();
        assert!(image(&short, &[], 0).is_err());
        assert!(image(&setup(16), &[], 0).is_err());
        assert!(image(&setup(0), &[], 0).is_err());
        assert!(image(&setup(1), &[], 1 << 32).is_err());
    }
}
