//! Hardware IDs (CHIDs: Microsoft's ComputerHardwareIds, fwupd's HWIDs) and a UKI's `.hwids`, which names the
//! DeviceTree for the machine they identify: how systemd-stub picks a `.dtbauto` where the firmware gives no
//! DeviceTree (systemd's src/fundamental/chid.c, src/boot/chid.c and pe.c).
use crate::log;
use sha1::{Digest, Sha1};
use std::fs;
use std::sync::OnceLock;

/// A CHID: a UUID, its bytes in the order it is written.
pub type Chid = [u8; 16];

/// What CHIDs are made of, as systemd-stub reads it: SMBIOS type 1's manufacturer, family, product name and
/// SKU and type 2's manufacturer and product (each as the firmware wrote it, empty when there is none), and
/// the panel's ID from its EDID.
#[derive(Default, Debug)]
pub struct Fields {
    pub smbios: [Vec<u8>; 6],
    pub panel: Option<String>,
}

const MANUFACTURER: usize = 0;
const FAMILY: usize = 1;
const PRODUCT_NAME: usize = 2;
const PRODUCT_SKU: usize = 3;
const BASEBOARD_MANUFACTURER: usize = 4;
const BASEBOARD_PRODUCT: usize = 5;
const PANEL: usize = 6;

/// The CHIDs systemd-stub looks up, the most specific first, each the fields it joins: its own with the panel
/// (17, 16, 15), then Microsoft's 3, 6, 8, 10, 4, 5, 7, 9 and 11. The others need BIOS fields it does not read.
const KINDS: [&[usize]; 12] = [
    &[MANUFACTURER, PRODUCT_SKU, PANEL],
    &[MANUFACTURER, FAMILY, PANEL],
    &[MANUFACTURER, FAMILY, PRODUCT_NAME, PANEL],
    &[MANUFACTURER, FAMILY, PRODUCT_NAME, PRODUCT_SKU, BASEBOARD_MANUFACTURER, BASEBOARD_PRODUCT],
    &[MANUFACTURER, PRODUCT_SKU, BASEBOARD_MANUFACTURER, BASEBOARD_PRODUCT],
    &[MANUFACTURER, PRODUCT_NAME, BASEBOARD_MANUFACTURER, BASEBOARD_PRODUCT],
    &[MANUFACTURER, FAMILY, BASEBOARD_MANUFACTURER, BASEBOARD_PRODUCT],
    &[MANUFACTURER, FAMILY, PRODUCT_NAME, PRODUCT_SKU],
    &[MANUFACTURER, FAMILY, PRODUCT_NAME],
    &[MANUFACTURER, PRODUCT_SKU],
    &[MANUFACTURER, PRODUCT_NAME],
    &[MANUFACTURER, FAMILY],
];

/// Microsoft's namespace for them, 70ffd812-4c7f-4c7d-0000-000000000000.
const NAMESPACE: Chid = [0x70, 0xff, 0xd8, 0x12, 0x4c, 0x7f, 0x4c, 0x7d, 0, 0, 0, 0, 0, 0, 0, 0];

/// An SMBIOS string as it is hashed: without leading spaces, then leading zeros, and trailing spaces, in UTF-16
/// as systemd-stub decodes UTF-8 (xstrn8_to_16: what is not a character of the BMP is left out).
fn hashable(s: &[u8]) -> Vec<u16> {
    let s = &s[..s.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1)];
    let s = &s[s.iter().position(|&b| b != b' ').unwrap_or(s.len())..];
    let mut s = &s[s.iter().position(|&b| b != b'0').unwrap_or(s.len())..];
    let mut v = vec![];
    while let Some(&b) = s.first() {
        let (len, bits) = match b {
            0..0x80 => (1, b as u32),
            _ if b & 0xe0 == 0xc0 => (2, b as u32 & 0x1f),
            _ if b & 0xf0 == 0xe0 => (3, b as u32 & 0x0f),
            _ if b & 0xf8 == 0xf0 => (4, b as u32 & 0x07),
            _ if b & 0xfc == 0xf8 => (5, b as u32 & 0x03),
            _ if b & 0xfe == 0xfc => (6, b as u32 & 0x01),
            _ => (1, u32::MAX),
        };
        let rest = s.get(1..len).filter(|r| r.iter().all(|&c| c & 0xc0 == 0x80));
        let c = rest.map_or(u32::MAX, |r| r.iter().fold(bits, |c, &r| c << 6 | (r & 0x3f) as u32));
        if c < 0xd800 || (0xe000..0x10000).contains(&c) {
            v.push(c as u16);
        }
        s = s.get(len..).unwrap_or_default();
    }
    v
}

impl Fields {
    /// Those of an SMBIOS table, as the kernel gives it; the panel's is apart.
    pub fn smbios(table: &[u8]) -> Fields {
        let mut f = Fields::default();
        // The first structure of a type, if it is as long as systemd-stub needs.
        let first = |kind: u8, min: usize| {
            crate::extras::structures(table).find(|(h, _)| h[0] == kind).filter(|(h, _)| h.len() >= min)
        };
        let string = |(h, s): (&[u8], &[u8]), at: usize| {
            let n = *h.get(at)? as usize;
            s.split(|&b| b == 0).nth(n.checked_sub(1)?).map(<[u8]>::to_vec)
        };
        for (kind, min, at, to) in [
            (1, 0x1b, 4, MANUFACTURER),
            (1, 0x1b, 5, PRODUCT_NAME),
            (1, 0x1b, 0x19, PRODUCT_SKU),
            (1, 0x1b, 0x1a, FAMILY),
            (2, 8, 4, BASEBOARD_MANUFACTURER),
            (2, 8, 5, BASEBOARD_PRODUCT),
        ] {
            f.smbios[to] = first(kind, min).and_then(|s| string(s, at)).unwrap_or_default();
        }
        f
    }

    /// The CHIDs systemd-stub looks up, in its order; those with the panel only when it is known.
    pub fn chids(&self) -> Vec<Chid> {
        let fields: Vec<Vec<u16>> = self.smbios.iter().map(|s| hashable(s)).collect();
        let panel: Option<Vec<u16>> = self.panel.as_ref().map(|p| p.encode_utf16().collect());
        let field = |i: usize| if i == PANEL { panel.as_deref() } else { Some(&fields[i][..]) };
        let chid = |kind: &[usize]| {
            let mut h = Sha1::new();
            h.update(NAMESPACE);
            for (n, &i) in kind.iter().enumerate() {
                if n > 0 {
                    h.update(b"&\0");
                }
                h.update(field(i)?.iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>());
            }
            let mut c: Chid = h.finalize()[..16].try_into().unwrap();
            c[6] = c[6] & 0x0f | 0x50;
            c[8] = c[8] & 0x3f | 0x80;
            Some(c)
        };
        KINDS.iter().filter_map(|k| chid(k)).collect()
    }
}

/// A panel's ID from its EDID: its maker's three letters and its product code, as systemd's edid_get_panel_id.
pub fn panel(edid: &[u8]) -> Option<String> {
    if edid.len() < 128 || edid[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return None;
    }
    let (maker, product) = (u16::from_be_bytes([edid[8], edid[9]]), u16::from_le_bytes([edid[10], edid[11]]));
    let letter = |i: u16| Some(char::from(b'A' - 1 + u8::try_from(maker >> (5 * i) & 0x1f).ok().filter(|&l| l <= 26)?));
    Some(format!("{}{}{}{product:04x}", letter(2)?, letter(1)?, letter(0)?))
}

/// What a `.dtbauto` is chosen by, as systemd-stub has it: the first compatible of the DeviceTree the system
/// has, else the machine's CHIDs, which a `.hwids` maps to one.
#[derive(Debug)]
pub enum Machine {
    Tree(Vec<u8>),
    Ids(Vec<Chid>),
}

impl Machine {
    /// This machine: the DeviceTree psboot's kernel has (as its stub gave it the firmware's, or its own); where
    /// it has none, or one without a compatible (an empty one, as Linux makes on ACPI machines), the SMBIOS
    /// table and the EDID of the built-in panel that is connected, as the kernel gives them.
    pub fn this() -> &'static Machine {
        static THIS: OnceLock<Machine> = OnceLock::new();
        THIS.get_or_init(|| {
            let tree = fs::read("/proc/device-tree/compatible").ok();
            if let Some(c) = tree.as_deref().and_then(first).filter(|c| !c.is_empty()) {
                return Machine::Tree(c.to_vec());
            }
            let mut f = fs::read(crate::extras::DMI).map(|t| Fields::smbios(&t)).unwrap_or_default();
            f.panel = built_in_panel();
            Machine::Ids(f.chids())
        })
    }

    /// The compatible of the `.dtbauto` for this machine, given the `.hwids` beside it.
    pub fn wanted(&self, hwids: Option<&[u8]>) -> Option<Vec<u8>> {
        match self {
            Machine::Tree(c) => Some(c.clone()),
            Machine::Ids(chids) => match lookup(hwids?, chids, DEVICETREE) {
                Ok(d) => d.and_then(|d| d.value).map(<[u8]>::to_vec),
                Err(e) => {
                    log!("a .hwids {e}: no DeviceTree chosen by hardware ID");
                    None
                }
            },
        }
    }
}

/// The first string of a list of them (a `compatible`).
fn first(list: &[u8]) -> Option<&[u8]> {
    list.split(|&b| b == 0).next()
}

/// The first compatible of a DeviceTree's root.
pub fn compatible(dtb: &[u8]) -> Option<Vec<u8>> {
    let t = crate::fdt::Fdt::read(dtb).ok()?;
    t.root.prop("compatible").and_then(first).map(<[u8]>::to_vec)
}

/// The built-in panel's ID: the first connected eDP, LVDS or DSI connector's, by name. The firmware's EDID is
/// not there for Linux: this is where the kernel has a driver for the panel.
fn built_in_panel() -> Option<String> {
    let mut d: Vec<_> = fs::read_dir("/sys/class/drm").ok()?.flatten().map(|e| e.path()).collect();
    d.sort();
    d.iter()
        .filter(|p| {
            p.file_name().is_some_and(|n| ["-eDP-", "-LVDS-", "-DSI-"].iter().any(|k| n.to_string_lossy().contains(k)))
        })
        .filter(|p| fs::read_to_string(p.join("status")).is_ok_and(|s| s.trim() == "connected"))
        .find_map(|p| panel(&fs::read(p.join("edid")).ok()?))
}

/// The kinds of `Device` records of a `.hwids`.
pub const DEVICETREE: u32 = 1;
pub const UEFI_FW: u32 = 2;
/// A `Device` record: its descriptor (kind and size), CHID, and the offsets of its name and value.
const DEVICE: usize = 28;

/// A record of a `.hwids` found: its name and value (a compatible, or a firmware ID), each if it has one.
#[derive(Debug, PartialEq)]
pub struct Device<'a> {
    pub name: Option<&'a [u8]>,
    pub value: Option<&'a [u8]>,
}

/// The record of `kind` in `hwids` for the first of `chids` it has, as systemd's chid_match: records up to one
/// that is zeros, or the last that ends before the section does, then the strings they point at. A record of
/// a kind systemd does not know, or one whose strings are not in the section, makes it all invalid.
pub fn lookup<'a>(hwids: &'a [u8], chids: &[Chid], kind: u32) -> Result<Option<Device<'a>>, &'static str> {
    let u32_at = |i: usize| u32::from_le_bytes(hwids[i..i + 4].try_into().unwrap());
    let string = |at: u32| -> Result<Option<&[u8]>, &'static str> {
        let rest = hwids.get(at as usize..).ok_or("has a string past its end")?;
        match rest.iter().position(|&b| b == 0) {
            _ if at == 0 => Ok(None),
            Some(end) => Ok(Some(&rest[..end])),
            None => Err("has a string without its end"),
        }
    };
    let mut devices = vec![];
    for at in (0..).map(|n| n * DEVICE).take_while(|at| at + DEVICE < hwids.len()) {
        let descriptor = u32_at(at);
        if descriptor == 0 {
            break;
        }
        if !matches!(descriptor >> 28, DEVICETREE | UEFI_FW) {
            return Err("has a record of a kind psboot does not know");
        }
        let (name, value) = (string(u32_at(at + 20))?, string(u32_at(at + 24))?);
        let mut chid: Chid = hwids[at + 4..at + 20].try_into().unwrap();
        // Written as an EFI_GUID: its first three fields little-endian.
        chid[..4].reverse();
        chid[4..6].reverse();
        chid[6..8].reverse();
        devices.push((descriptor >> 28, chid, Device { name, value }));
    }
    let found = chids.iter().find_map(|c| devices.iter().position(|(k, d, _)| *k == kind && d == c));
    Ok(found.map(|i| devices.swap_remove(i).2))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn uuid(s: &str) -> Chid {
        let hex: String = s.chars().filter(|c| *c != '-').collect();
        std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
    }

    /// Manufacturer, family, product name and SKU, baseboard manufacturer and product; the panel.
    pub fn fields(s: [&str; 6], panel: Option<&str>) -> Fields {
        let smbios = s.map(|s| s.as_bytes().to_vec());
        Fields { smbios, panel: panel.map(String::from) }
    }

    /// A `.hwids` as ukify (and systemd's generate-hwids-section.py) builds one: for each (kind, name, value)
    /// a record per CHID, sorted, then one of zeros, then the strings, sorted, each once.
    pub fn hwids(devices: &[(u32, &str, &str, &[&str])]) -> Vec<u8> {
        let mut strings: Vec<&str> = devices.iter().flat_map(|d| [d.1, d.2]).collect();
        strings.sort();
        strings.dedup();
        let records: usize = devices.iter().map(|d| d.3.len()).sum::<usize>() + 1;
        let mut offsets = std::collections::HashMap::new();
        let mut blob = vec![];
        for s in strings {
            offsets.insert(s, (records * DEVICE + blob.len()) as u32);
            blob.extend(s.as_bytes());
            blob.push(0);
        }
        let mut out = vec![];
        for (kind, name, value, chids) in devices {
            let mut chids: Vec<Chid> = chids.iter().map(|c| uuid(c)).collect();
            chids.sort();
            for mut c in chids {
                c[..4].reverse();
                c[4..6].reverse();
                c[6..8].reverse();
                out.extend((kind << 28 | DEVICE as u32).to_le_bytes());
                out.extend(c);
                out.extend(offsets[name].to_le_bytes());
                out.extend(offsets[value].to_le_bytes());
            }
        }
        out.extend([0; DEVICE]);
        [out, blob].concat()
    }

    #[test]
    fn chids_as_fwupd() {
        // systemd's src/test/test-chid.c (main 1000e6f7, the same in v262): `fwupdtool hwids` of an MSI board.
        let msi = "Micro-Star International Co., Ltd.";
        let board = [
            msi,
            "To be filled by O.E.M.",
            "MS-7D70",
            "To be filled by O.E.M.",
            msi,
            "MPG X670E CARBON WIFI (MS-7D70)",
        ];
        let f = fields(board, None);
        let want = [
            "01e09b32-de05-56ca-b9d1-9486ad5f381d", // 3
            "28ac9cf2-5bde-59f7-aebe-4b3d008090fe", // 6
            "1c092f1d-dc7b-564f-8a3d-128d7292fab8", // 8
            "28ac9cf2-5bde-59f7-aebe-4b3d008090fe", // 10
            "cad87a11-1813-507b-9aab-9a5f457b649c", // 4
            "377c823d-60d1-55b0-9678-76cd2af9d086", // 5
            "e821e0e2-e11a-5e94-bf5d-ffe53c5e5048", // 7
            "c12c1f4a-332d-5d72-aa36-7a3d413b479a", // 9
            "e821e0e2-e11a-5e94-bf5d-ffe53c5e5048", // 11
        ];
        assert_eq!(f.chids(), want.map(uuid));
        // Spaces around it and zeros before it are not hashed: the same as above.
        let mut g = fields(board, None);
        g.smbios[PRODUCT_NAME] = b"  00MS-7D70  ".to_vec();
        assert_eq!(g.chids(), f.chids());
        assert_eq!(fields([msi, "", "", "", "", ""], Some("ABC1234")).chids().len(), 12);
    }

    /// systemd's src/boot/test-chid-match.c and src/boot/hwids/test/*.json (main 1000e6f7, the same in v262).
    fn systemd_hwids() -> Vec<u8> {
        hwids(&[
            (DEVICETREE, "Device 1", "test,device-1", &["75caebc1-5b41-5d33-a262-154720304180"]),
            (
                DEVICETREE,
                "Device 2",
                "test,device-2",
                &["6ff16153-a32f-548a-9cd7-3574a5d0caa4", "0afb4762-c5bb-5fba-887b-d56ce73ee793"],
            ),
            (
                DEVICETREE,
                "Device 3",
                "test,device-3",
                &["06b74502-e5d8-5ecd-a67a-e77654cf3b17", "a8d84e4e-23d9-5629-86da-a49d859b5cde"],
            ),
            (
                UEFI_FW,
                "Device 4",
                "test,vmware",
                &["208a77d5-ba4b-518a-8ea7-18eab0e50654", "4a8a248d-9e6b-5216-b83e-6cdf9bde8d0d"],
            ),
        ])
    }

    #[test]
    fn as_systemd_matches() {
        let h = systemd_hwids();
        let cases = [
            (
                fields(["First Vendor", "Laptop X", "Device 1", "KD01", "First ODM", "FODM1"], Some("TST42")),
                DEVICETREE,
                "Device 1",
                "test,device-1",
            ),
            (
                fields(["Second Vendor", "Laptop 2", "Device 2", "KD02", "Second ODM", "SODM2"], None),
                DEVICETREE,
                "Device 2",
                "test,device-2",
            ),
            (
                fields(["First Vendor", "Tablet Y", "Device 3", "KD03", "First ODM", "FODM2"], None),
                DEVICETREE,
                "Device 3",
                "test,device-3",
            ),
            (
                fields(["VMware, Inc.", "VMware", "VMware20,1", "0000000000000001", "VMware, Inc.", "VBSA"], None),
                UEFI_FW,
                "Device 4",
                "test,vmware",
            ),
        ];
        for (f, kind, name, value) in cases {
            let d = lookup(&h, &f.chids(), kind).unwrap().unwrap();
            assert_eq!((d.name, d.value), (Some(name.as_bytes()), Some(value.as_bytes())));
        }
        // Device 1 by its panel first: without one, its maker and family, which Device 2 has.
        let f = fields(["First Vendor", "Laptop X", "Device 1", "KD01", "First ODM", "FODM1"], None);
        assert_eq!(Machine::Ids(f.chids()).wanted(Some(&h)).as_deref(), Some(&b"test,device-2"[..]));
        let f = fields(["First Vendor", "Laptop Z", "Device 1", "KD01", "First ODM", "FODM1"], None);
        assert_eq!(lookup(&h, &f.chids(), DEVICETREE), Ok(None));
        let m = Machine::Ids(cases_chids());
        assert_eq!(m.wanted(Some(&h)).as_deref(), Some(&b"test,device-2"[..]));
        assert_eq!(m.wanted(None), None);
        assert_eq!(Machine::Tree(b"x,y".to_vec()).wanted(None).as_deref(), Some(&b"x,y"[..]));
    }

    fn cases_chids() -> Vec<Chid> {
        fields(["Second Vendor", "Laptop 2", "Device 2", "KD02", "Second ODM", "SODM2"], None).chids()
    }

    #[test]
    fn bad_hwids() {
        let h = systemd_hwids();
        let chids = cases_chids();
        let set = |at: usize, v: u32| {
            let mut b = h.clone();
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            b
        };
        // Device 2 by its record at 2 (6ff16153), after one at 1 (0afb4762).
        assert!(lookup(&h, &chids, DEVICETREE).unwrap().is_some());
        // Cut short anywhere: no panic; cut in the strings, a string without its end.
        for n in 0..h.len() {
            let _ = lookup(&h[..n], &chids, DEVICETREE);
        }
        assert!(lookup(&h[..h.len() - 1], &chids, DEVICETREE).is_err());
        assert_eq!(lookup(&[], &chids, DEVICETREE), Ok(None));
        assert_eq!(lookup(&[0; DEVICE + 1], &chids, DEVICETREE), Ok(None));
        // An offset past the end, an unknown kind, a huge size.
        assert!(lookup(&set(DEVICE + 24, u32::MAX), &chids, DEVICETREE).is_err());
        assert!(lookup(&set(DEVICE + 20, h.len() as u32), &chids, DEVICETREE).is_err());
        assert!(lookup(&set(0, 3 << 28 | 28), &chids, DEVICETREE).is_err());
        let huge = set(2 * DEVICE, 1 << 28 | 0x0fff_ffff);
        assert_eq!(lookup(&huge, &chids, DEVICETREE).unwrap().unwrap().value, Some(&b"test,device-2"[..]));
        // No compatible, an empty one, a zero record before it: no match.
        assert_eq!(lookup(&set(2 * DEVICE + 24, 0), &chids, DEVICETREE).unwrap().unwrap().value, None);
        let empty = set(2 * DEVICE + 24, h.len() as u32 - 1);
        assert_eq!(lookup(&empty, &chids, DEVICETREE).unwrap().unwrap().value, Some(&b""[..]));
        assert_eq!(Machine::Ids(chids.clone()).wanted(Some(&empty)).as_deref(), Some(&b""[..]));
        assert_eq!(lookup(&set(DEVICE, 0), &chids, DEVICETREE), Ok(None));
        assert_eq!(Machine::Ids(chids).wanted(Some(&set(0, 3 << 28))), None);
    }

    #[test]
    fn smbios_fields_and_panel() {
        let mut t = vec![1u8, 0x1b, 0, 0, 1, 2, 0, 0];
        t.extend([0; 0x11]);
        t.extend([3, 0]);
        t.extend(b" Maker \0Model\0SKU1\0\0");
        t.extend([2, 8, 0, 0, 1, 0, 0, 0]);
        t.extend(b"Board maker\0\0");
        t.extend([127, 4, 0, 0, 0, 0]);
        let f = Fields::smbios(&t);
        let want: [&[u8]; 6] = [b" Maker ", b"", b"Model", b"SKU1", b"Board maker", b""];
        assert_eq!(f.smbios, want.map(<[u8]>::to_vec));
        // Type 1 too short for a SKU and family: systemd reads none of it.
        t[1] = 0x19;
        t.drain(0x19..0x1b);
        assert_eq!(Fields::smbios(&t).smbios[MANUFACTURER], b"");
        assert_eq!(Fields::smbios(&t).smbios[BASEBOARD_MANUFACTURER], b"Board maker");
        assert_eq!(Fields::smbios(&t[..5]).smbios, Fields::default().smbios);
        // An EDID: "BOE", product 0x0a1c.
        let mut e = vec![0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];
        e.extend([0x09, 0xe5, 0x1c, 0x0a]);
        e.resize(128, 0);
        assert_eq!(panel(&e).as_deref(), Some("BOE0a1c"));
        assert_eq!(panel(&e[..127]), None);
        e[8] = 0x7f;
        assert_eq!(panel(&e), None);
        assert_eq!(hashable(b"\xc3\xa9\xf0\x9f\x98\x80\xff0"), [0xe9, 0x30]);
    }
}
