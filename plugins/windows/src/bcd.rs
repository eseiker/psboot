//! A Boot Configuration Data store for Windows' boot manager: a registry hive (regf) with one boot loader in it,
//! for a VHD(X) or a WIM image.
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const SZ: u32 = 1;
const BINARY: u32 = 3;
const DWORD: u32 = 4;
const MULTI_SZ: u32 = 7;

// Element types, as Microsoft's BcdLibraryElementTypes and the like (and systeminformer's ntbcd.h) name them.
/// BcdLibraryDevice_ApplicationDevice.
const APPLICATION_DEVICE: u32 = 0x1100_0001;
/// BcdLibraryString_ApplicationPath.
const APPLICATION_PATH: u32 = 0x1200_0002;
/// BcdLibraryString_Description.
const DESCRIPTION: u32 = 0x1200_0004;
/// BcdBootMgrObjectList_DisplayOrder.
const DISPLAY_ORDER: u32 = 0x2400_0001;
/// BcdBootMgrObject_DefaultObject.
const DEFAULT_OBJECT: u32 = 0x2300_0003;
/// BcdBootMgrInteger_Timeout.
const TIMEOUT: u32 = 0x2500_0004;
/// BcdOSLoaderDevice_OSDevice.
const OS_DEVICE: u32 = 0x2100_0001;
/// BcdOSLoaderString_SystemRoot.
const SYSTEM_ROOT: u32 = 0x2200_0002;
/// BcdOSLoaderBoolean_DetectKernelAndHal.
const DETECT_HAL: u32 = 0x2600_0010;
/// BcdOSLoaderBoolean_WinPEMode.
const WINPE: u32 = 0x2600_0022;
/// BcdDeviceInteger_SdiDevice.
const SDI_DEVICE: u32 = 0x3100_0003;
/// BcdDeviceInteger_SdiPath.
const SDI_PATH: u32 = 0x3200_0004;

// Object types: an application of the firmware (the boot manager) or of the boot manager (a loader), or a device's
// options.
const OBJECT_BOOTMGR: u32 = 0x1010_0002;
const OBJECT_OSLOADER: u32 = 0x1020_0003;
const OBJECT_DEVICE: u32 = 0x3000_0000;

const BOOTMGR: &str = "{9dea862c-5cdd-4e70-acc1-f32b344d4795}";
/// Windows Setup's own boot loader and its ramdisk options.
const LOADER: &str = "{7619dcc9-fafe-11d9-b411-000476eba25f}";
const RAMDISK: &str = "{7619dcc8-fafe-11d9-b411-000476eba25f}";

/// Where a device element points.
pub enum Dev<'a> {
    /// The device the boot manager came from.
    Boot,
    /// A partition: (GPT: partition GUID, disk GUID; MBR: byte offset, disk signature, both little endian).
    Part { gpt: bool, part: [u8; 16], disk: [u8; 16] },
    /// A VHD(X) file on a device.
    Vhd(&'a Dev<'a>, &'a str),
    /// A WIM file on a device, in RAM.
    Ramdisk(&'a Dev<'a>, &'a str),
}

impl Dev<'_> {
    /// The descriptor alone: 72 bytes for a boot device or a partition.
    fn descriptor(&self) -> Vec<u8> {
        match self {
            Dev::Boot => header(5, 0, 0x48, 56),
            Dev::Part { gpt, part, disk } => {
                let mut d = header(6, 0, 0x48, 0);
                d.extend(part);
                d.extend(0u32.to_le_bytes());
                d.extend((!gpt as u32).to_le_bytes());
                d.extend(disk);
                d.extend([0; 16]);
                d
            }
            Dev::Vhd(on, path) | Dev::Ramdisk(on, path) => {
                let vhd = matches!(self, Dev::Vhd(..));
                let path = utf16(path);
                let start = if vhd { 88 } else { 52 };
                let total = start + 16 + 72 + path.len();
                let mut d = if vhd {
                    // The partition in the image: any.
                    let mut d = header(6, 0, total - 16, 16);
                    d.extend(6u32.to_le_bytes());
                    d.extend([0; 28]);
                    d.extend(((total - 72) as u64).to_le_bytes());
                    d.extend(5u32.to_le_bytes());
                    d
                } else {
                    let mut d = header(0, 1, total - 16, 0);
                    d.extend(3u32.to_le_bytes());
                    d.extend([0; 20]);
                    d
                };
                d.extend(1u32.to_le_bytes());
                d.extend(((total - start - 4) as u32).to_le_bytes());
                d.extend(5u32.to_le_bytes());
                d.extend(on.descriptor());
                d.extend(path);
                d
            }
        }
    }

    /// The length of the paths in it.
    fn paths(&self) -> usize {
        match self {
            Dev::Vhd(on, p) | Dev::Ramdisk(on, p) => p.len() + on.paths(),
            _ => 0,
        }
    }

    /// The element: its options' GUID, then the descriptor.
    fn element(&self) -> Vec<u8> {
        let mut e = match self {
            Dev::Ramdisk(..) => guid(RAMDISK).to_vec(),
            _ => vec![0; 16],
        };
        e.extend(self.descriptor());
        e
    }
}

/// Type, flags, size, a reserved word, then `zeros`.
fn header(ty: u32, flags: u32, size: usize, zeros: usize) -> Vec<u8> {
    let mut h = Vec::new();
    for w in [ty, flags, size as u32, 0] {
        h.extend(w.to_le_bytes());
    }
    h.extend(vec![0; zeros]);
    h
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// A `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` GUID as the firmware and Windows store it.
pub fn guid(s: &str) -> [u8; 16] {
    let hex: Vec<u8> = s.bytes().filter(u8::is_ascii_hexdigit).collect();
    let b = |i: usize| u8::from_str_radix(core::str::from_utf8(&hex[2 * i..2 * i + 2]).unwrap_or("0"), 16).unwrap_or(0);
    let mut g = [0; 16];
    for (i, &j) in [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15].iter().enumerate() {
        g[i] = b(j);
    }
    g
}

/// NT's longest path; with texts no longer, every size in the hive fits its field.
const MAX_TEXT: usize = 32767;

/// The store: the boot manager starts `title` from `dev` at once.
pub fn store(title: &str, dev: &Dev) -> Result<Vec<u8>, String> {
    if title.len() + dev.paths() > MAX_TEXT {
        return Err("a name too long for the boot manager".into());
    }
    let wim = matches!(dev, Dev::Ramdisk(..));
    let el = |id: u32, ty: u32, data: Vec<u8>| Key::new(&hex(id)).value("Element", ty, data);
    let sz = |s: &str| utf16(s);
    let object = |id: &str, ty: u32, elements: Vec<Key>| {
        Key::new(id)
            .key(Key::new("Description").value("Type", DWORD, ty.to_le_bytes().to_vec()))
            .key(elements.into_iter().fold(Key::new("Elements"), Key::key))
    };
    let mut loader = vec![
        el(APPLICATION_DEVICE, BINARY, dev.element()),
        el(
            APPLICATION_PATH,
            SZ,
            sz(if wim { "\\windows\\system32\\boot\\winload.efi" } else { "\\windows\\system32\\winload.efi" }),
        ),
        el(DESCRIPTION, SZ, sz(title)),
        el(OS_DEVICE, BINARY, dev.element()),
        el(SYSTEM_ROOT, SZ, sz("\\windows")),
        el(DETECT_HAL, BINARY, vec![1]),
    ];
    if wim {
        loader.push(el(WINPE, BINARY, vec![1]));
    }
    let mut objects = Key::new("Objects")
        .key(object(
            BOOTMGR,
            OBJECT_BOOTMGR,
            vec![
                el(APPLICATION_DEVICE, BINARY, Dev::Boot.element()),
                el(DESCRIPTION, SZ, sz("Windows Boot Manager")),
                el(DEFAULT_OBJECT, SZ, sz(LOADER)),
                el(DISPLAY_ORDER, MULTI_SZ, [sz(LOADER), vec![0, 0]].concat()),
                el(TIMEOUT, BINARY, 0u64.to_le_bytes().to_vec()),
            ],
        ))
        .key(object(LOADER, OBJECT_OSLOADER, loader));
    if wim {
        objects = objects.key(object(
            RAMDISK,
            OBJECT_DEVICE,
            vec![
                el(DESCRIPTION, SZ, sz("Ramdisk Options")),
                el(SDI_DEVICE, BINARY, Dev::Boot.element()),
                el(SDI_PATH, SZ, sz("\\boot\\boot.sdi")),
            ],
        ));
    }
    let description = Key::new("Description")
        .value("KeyName", SZ, sz("BCD00000000"))
        .value("System", DWORD, 1u32.to_le_bytes().to_vec())
        .value("TreatAsSystem", DWORD, 1u32.to_le_bytes().to_vec());
    Ok(hive(&Key::new("NewStoreRoot").key(description).key(objects)))
}

fn hex(n: u32) -> String {
    (0..8).rev().map(|i| char::from(b"0123456789abcdef"[(n >> (4 * i)) as usize & 15])).collect()
}

/// A registry key.
pub struct Key {
    name: String,
    values: Vec<(String, u32, Vec<u8>)>,
    keys: Vec<Key>,
}

impl Key {
    pub fn new(name: &str) -> Key {
        Key { name: name.into(), values: Vec::new(), keys: Vec::new() }
    }

    pub fn value(mut self, name: &str, ty: u32, data: Vec<u8>) -> Key {
        self.values.push((name.into(), ty, data));
        self
    }

    pub fn key(mut self, k: Key) -> Key {
        self.keys.push(k);
        self
    }
}

const NONE: u32 = u32::MAX;
/// A key's name is ASCII; the root's flags add hive entry and no delete.
const COMP_NAME: u16 = 0x20;
const ROOT: u16 = 0x2c;

/// The cells of one hive bin, at offsets from the first bin's start.
struct Cells(Vec<u8>);

impl Cells {
    /// A cell for `len` bytes of data: its offset.
    fn add(&mut self, len: usize) -> usize {
        let at = self.0.len();
        let size = (len + 4).next_multiple_of(8);
        self.0.extend((-(size as i32)).to_le_bytes());
        self.0.resize(at + size, 0);
        at
    }

    fn put(&mut self, data: &[u8]) -> usize {
        let at = self.add(data.len());
        self.0[at + 4..at + 4 + data.len()].copy_from_slice(data);
        at
    }

    fn set(&mut self, at: usize, data: &[u8]) {
        self.0[at + 4..at + 4 + data.len()].copy_from_slice(data);
    }

    /// `k` and all below it: its nk cell.
    fn key(&mut self, k: &Key, parent: usize, sk: usize) -> usize {
        let nk = self.add(76 + k.name.len());
        let mut subkeys: Vec<(String, usize)> =
            k.keys.iter().map(|s| (s.name.to_ascii_uppercase(), self.key(s, nk, sk))).collect();
        subkeys.sort();
        let list = if subkeys.is_empty() {
            NONE as usize
        } else {
            let mut lh = b"lh".to_vec();
            lh.extend((subkeys.len() as u16).to_le_bytes());
            for (name, at) in &subkeys {
                let hash = name.bytes().fold(0u32, |h, c| h.wrapping_mul(37).wrapping_add(c as u32));
                lh.extend((*at as u32).to_le_bytes());
                lh.extend(hash.to_le_bytes());
            }
            self.put(&lh)
        };
        let vks: Vec<u8> = k
            .values
            .iter()
            .flat_map(|(name, ty, data)| {
                let (size, at) = if data.len() <= 4 {
                    let mut inline = [0; 4];
                    inline[..data.len()].copy_from_slice(data);
                    (data.len() as u32 | 1 << 31, u32::from_le_bytes(inline))
                } else {
                    (data.len() as u32, self.put(data) as u32)
                };
                let mut vk = b"vk".to_vec();
                vk.extend((name.len() as u16).to_le_bytes());
                for w in [size, at, *ty] {
                    vk.extend(w.to_le_bytes());
                }
                vk.extend([1, 0, 0, 0]);
                vk.extend(name.bytes());
                (self.put(&vk) as u32).to_le_bytes()
            })
            .collect();
        let values = if vks.is_empty() { NONE as usize } else { self.put(&vks) };
        let max = |it: &mut dyn Iterator<Item = usize>| it.max().unwrap_or(0) as u32;
        let mut cell = b"nk".to_vec();
        cell.extend((if parent == NONE as usize { ROOT } else { COMP_NAME }).to_le_bytes());
        cell.extend([0; 12]);
        for w in [
            parent as u32,
            subkeys.len() as u32,
            0,
            list as u32,
            NONE,
            k.values.len() as u32,
            values as u32,
            sk as u32,
            NONE,
            max(&mut k.keys.iter().map(|s| 2 * s.name.len())),
            0,
            max(&mut k.values.iter().map(|v| 2 * v.0.len())),
            max(&mut k.values.iter().map(|v| v.2.len())),
            0,
        ] {
            cell.extend(w.to_le_bytes());
        }
        cell.extend((k.name.len() as u16).to_le_bytes());
        cell.extend([0, 0]);
        cell.extend(k.name.bytes());
        self.set(nk, &cell);
        nk
    }
}

/// The hive: a base block, then one bin.
pub fn hive(root: &Key) -> Vec<u8> {
    let mut cells = Cells(vec![0; 32]);
    let sk = cells.add(20 + SD.len());
    let root_at = cells.key(root, NONE as usize, sk);
    let mut count = 0u32;
    fn keys(k: &Key, n: &mut u32) {
        *n += 1;
        k.keys.iter().for_each(|s| keys(s, n));
    }
    keys(root, &mut count);
    let mut cell = b"sk\0\0".to_vec();
    for w in [sk as u32, sk as u32, count, SD.len() as u32] {
        cell.extend(w.to_le_bytes());
    }
    cell.extend(SD);
    cells.set(sk, &cell);
    let used = cells.0.len();
    let size = used.next_multiple_of(4096);
    cells.0.resize(size, 0);
    if size > used {
        cells.0[used..used + 4].copy_from_slice(&((size - used) as i32).to_le_bytes());
    }
    let bin = &mut cells.0;
    bin[..4].copy_from_slice(b"hbin");
    bin[8..12].copy_from_slice(&(size as u32).to_le_bytes());
    let mut base = vec![0; 4096];
    base[..4].copy_from_slice(b"regf");
    for (at, w) in
        [(4, 1), (8, 1), (20, 1), (24, 3), (28, 0), (32, 1), (36, root_at as u32), (40, size as u32), (44, 1)]
    {
        base[at..at + 4].copy_from_slice(&u32::to_le_bytes(w));
    }
    let sum = (0..127).fold(0u32, |x, i| x ^ u32::from_le_bytes(base[4 * i..4 * i + 4].try_into().unwrap_or_default()));
    base[508..512].copy_from_slice(&sum.to_le_bytes());
    base.extend(&cells.0);
    base
}

/// Self-relative: owner and group SYSTEM, everyone may do anything.
const SD: [u8; 72] = [
    1, 0, 4, 0x80, 20, 0, 0, 0, 32, 0, 0, 0, 0, 0, 0, 0, 44, 0, 0, 0, // header
    1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0, // S-1-5-18
    1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0, // S-1-5-18
    2, 0, 28, 0, 1, 0, 0, 0, // ACL
    0, 0, 20, 0, 0x3f, 0, 0x0f, 0, 1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, // allow KEY_ALL_ACCESS to S-1-1-0
];

#[cfg(test)]
mod tests {
    use super::*;

    const DISK: &str = "{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}";
    const PART: &str = "{11111111-2222-3333-4444-555555555555}";

    /// Bytes of a .reg export (hex:..), as Windows wrote them.
    fn reg(s: &str) -> Vec<u8> {
        s.split(',').map(|b| u8::from_str_radix(b.trim(), 16).unwrap()).collect()
    }

    #[test]
    fn devices() {
        let gpt = Dev::Part { gpt: true, part: guid(PART), disk: guid(DISK) };
        let e = gpt.element();
        assert_eq!(e.len(), 88);
        assert_eq!(&e[16..32], &[6, 0, 0, 0, 0, 0, 0, 0, 0x48, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&e[32..36], &[0x11; 4]);
        assert_eq!(&e[52..56], &[0, 0, 0, 0]);
        // Windows 7's own: an MBR partition at 1 MiB on disk 2344a9ff.
        let mut off = [0; 16];
        off[..8].copy_from_slice(&0x10_0000u64.to_le_bytes());
        let mut sig = [0; 16];
        sig[..4].copy_from_slice(&0x2344_a9ffu32.to_le_bytes());
        let mbr = Dev::Part { gpt: false, part: off, disk: sig };
        let win7 = "00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,06,00,00,00,00,00,00,00,48,00,00,00,00,00,00,00,\
                    00,00,10,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,01,00,00,00,ff,a9,44,23,00,00,00,00,\
                    00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00";
        assert_eq!(mbr.element(), reg(win7));
        // Its WinRE, with the ramdisk options' GUID ours.
        let path = "\\Recovery\\3afd365c-4349-11e3-b0da-a722f0df0a34\\Winre.wim";
        let winre = Dev::Ramdisk(&mbr, path).element();
        assert_eq!(winre.len(), 254);
        assert_eq!(
            &winre[16..68],
            &reg("00,00,00,00,01,00,00,00,ee,00,00,00,00,00,00,00,03,00,00,00,00,00,00,00,\
            00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,01,00,00,00,c6,00,00,00,05,00,00,00")[..]
        );
        assert_eq!(&winre[68..140], &mbr.element()[16..]);
        let vhd = Dev::Vhd(&gpt, "\\a.vhdx").element();
        assert_eq!(vhd.len(), 176 + 16);
        assert_eq!(&vhd[24..28], &(176u32).to_le_bytes());
        assert_eq!(&vhd[80..104], &[0x78, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 0x64, 0, 0, 0, 5, 0, 0, 0]);
        assert_eq!(&vhd[104..176], &gpt.element()[16..]);
    }

    #[test]
    fn hive_layout() {
        let h = store("Windows", &Dev::Ramdisk(&Dev::Boot, "\\sources\\boot.wim")).unwrap();
        let long = "x".repeat(MAX_TEXT);
        assert!(store(&long, &Dev::Boot).is_ok());
        assert!(store(&long, &Dev::Vhd(&Dev::Boot, "\\a.vhdx")).is_err());
        assert_eq!(&h[..4], b"regf");
        assert_eq!(h.len() % 4096, 0);
        let sum = (0..128).fold(0u32, |x, i| x ^ u32::from_le_bytes(h[4 * i..4 * i + 4].try_into().unwrap()));
        assert_eq!(sum, 0);
        assert_eq!(&h[4096..4100], b"hbin");
        let root = u32::from_le_bytes(h[36..40].try_into().unwrap()) as usize + 4096;
        assert_eq!(&h[root + 4..root + 6], b"nk");
        assert_eq!(&h[root + 80..root + 92], b"NewStoreRoot");
    }
}
