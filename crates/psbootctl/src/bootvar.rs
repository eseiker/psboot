//! The firmware boot manager's load options (Boot####) for a file on the ESP, and BootOrder.
use psboot_core::efivar::{self, GLOBAL, NV_BS_RT};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// LOAD_OPTION_ACTIVE.
const ACTIVE: u32 = 1;

fn var(name: &str) -> std::path::PathBuf {
    efivar::path(&efivar::name(name, GLOBAL))
}

fn set(name: &str, data: &[u8]) -> Result<(), String> {
    efivar::set(&var(name), &[&NV_BS_RT.to_le_bytes()[..], data].concat()).map_err(|e| format!("{name}: {e}"))
}

fn utf16(s: &str) -> Vec<u8> {
    efivar::utf16([s])
}

/// The text up to its NUL, and the bytes after it.
fn text(b: &[u8]) -> Option<(String, &[u8])> {
    let n = b.chunks_exact(2).position(|c| c == [0, 0])?;
    let w: Vec<u16> = b[..n * 2].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some((String::from_utf16_lossy(&w), &b[n * 2 + 2..]))
}

/// A load option: its description and device path.
pub fn option(label: &str, path: &[u8]) -> Vec<u8> {
    let mut v = ACTIVE.to_le_bytes().to_vec();
    v.extend((path.len() as u16).to_le_bytes());
    v.extend(utf16(label));
    v.extend(path);
    v
}

/// An option's description and the file its device path ends in.
pub fn parse(v: &[u8]) -> Option<(String, Option<String>)> {
    let len = u16::from_le_bytes([*v.get(4)?, *v.get(5)?]) as usize;
    let (label, rest) = text(v.get(6..)?)?;
    let mut p = rest.get(..len)?;
    let mut file = None;
    while p.len() >= 4 {
        let n = (u16::from_le_bytes([p[2], p[3]]) as usize).max(4);
        if p[..2] == [4, 4] {
            file = text(p.get(4..n)?).map(|t| t.0);
        }
        p = p.get(n..)?;
    }
    Some((label, file))
}

/// A device path to `file` on the GPT partition `part` (from 1), `start` and `size` in its disk's blocks.
pub fn path(part: u32, start: u64, size: u64, guid: [u8; 16], file: &str) -> Vec<u8> {
    let mut p = vec![4, 1, 42, 0];
    p.extend(part.to_le_bytes());
    p.extend(start.to_le_bytes());
    p.extend(size.to_le_bytes());
    p.extend(guid);
    p.extend([2, 2]);
    let f = utf16(file);
    p.extend([4, 4]);
    p.extend(((f.len() + 4) as u16).to_le_bytes());
    p.extend(f);
    p.extend([0x7f, 0xff, 4, 0]);
    p
}

/// The device path to `file` on the partition `esp` is mounted from, as sysfs and its disk's GPT say.
fn esp_path(esp: &Path, file: &str) -> Result<Vec<u8>, String> {
    let dev = fs::metadata(esp).map_err(|e| e.to_string())?.dev();
    let sys = format!("/sys/dev/block/{}:{}", libc::major(dev), libc::minor(dev));
    let sys = fs::canonicalize(&sys).map_err(|e| format!("{sys}: {e}"))?;
    let num = |f: &str| fs::read_to_string(sys.join(f)).ok()?.trim().parse::<u64>().ok();
    let (Some(part), Some(start), Some(size)) = (num("partition"), num("start"), num("size")) else {
        return Err(format!("{} is not on a partition", esp.display()));
    };
    let disk = sys.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let lbs = fs::read_to_string(format!("/sys/class/block/{disk}/queue/logical_block_size"));
    let lbs = lbs.ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(512);
    let table = psboot_blk::gpt::table(&Path::new("/dev").join(&disk), lbs);
    let e = table.iter().find(|e| e.n as u64 == part).ok_or_else(|| format!("/dev/{disk}: no GPT entry {part}"))?;
    let guid = psboot_blk::gpt::parse_guid(&e.uuid).ok_or("a bad partition GUID")?;
    Ok(path(part as u32, start * 512 / lbs, size * 512 / lbs, guid, file))
}

/// The load options there are: number, description, file.
pub fn list() -> Vec<(u16, String, Option<String>)> {
    let Ok(d) = fs::read_dir(efivar::path("")) else { return vec![] };
    let mut l: Vec<_> = d
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n = name.strip_prefix("Boot")?.strip_suffix(&format!("-{GLOBAL}"))?;
            let n = u16::from_str_radix(n, 16).ok().filter(|_| n.len() == 4)?;
            let (label, file) = parse(fs::read(e.path()).ok()?.get(4..)?)?;
            Some((n, label, file))
        })
        .collect();
    l.sort();
    l
}

pub fn order() -> Vec<u16> {
    let v = fs::read(var("BootOrder")).unwrap_or_default();
    v.get(4..).unwrap_or_default().chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

fn set_order(o: &[u16]) -> Result<(), String> {
    set("BootOrder", &o.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>())
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// A load option for `file` (`\EFI\...`) on the ESP, first in BootOrder: the one there is, else a new one.
pub fn add(esp: &Path, file: &str, label: &str) -> Result<u16, String> {
    let all = list();
    let mine = all.iter().find(|(_, _, f)| f.as_deref().is_some_and(|f| same(f, file))).map(|o| o.0);
    let n = mine.or_else(|| (0..=u16::MAX).find(|n| !all.iter().any(|o| o.0 == *n))).ok_or("no free Boot####")?;
    set(&format!("Boot{n:04X}"), &option(label, &esp_path(esp, file)?))?;
    let o: Vec<u16> = [n].into_iter().chain(order().into_iter().filter(|&x| x != n)).collect();
    set_order(&o)?;
    Ok(n)
}

/// Removes the load options for `file`; returns their numbers.
pub fn remove(file: &str) -> Result<Vec<u16>, String> {
    let gone: Vec<u16> =
        list().into_iter().filter(|(_, _, f)| f.as_deref().is_some_and(|f| same(f, file))).map(|o| o.0).collect();
    for n in &gone {
        efivar::unset(&var(&format!("Boot{n:04X}"))).map_err(|e| format!("Boot{n:04X}: {e}"))?;
    }
    if !gone.is_empty() {
        set_order(&order().into_iter().filter(|n| !gone.contains(n)).collect::<Vec<_>>())?;
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_load_option() {
        let guid = psboot_blk::gpt::parse_guid("0fc63daf-8483-4772-8e79-3d69d8477de4").unwrap();
        let p = path(1, 2048, 1048576, guid, "\\EFI\\psboot\\psboot.efi");
        assert_eq!(
            (p.len(), &p[..4], &p[42..44], &p[p.len() - 4..]),
            (42 + 4 + 46 + 4, &[4, 1, 42, 0][..], &[4, 4][..], &[0x7f, 0xff, 4, 0][..])
        );
        assert_eq!((&p[8..16], &p[16..24]), (&2048u64.to_le_bytes()[..], &1048576u64.to_le_bytes()[..]));
        let o = option("psboot", &p);
        assert_eq!(parse(&o), Some(("psboot".into(), Some("\\EFI\\psboot\\psboot.efi".into()))));
        assert_eq!(&o[..6], [1, 0, 0, 0, p.len() as u8, 0]);
        assert!(parse(&o[..20]).is_none());
    }
}
