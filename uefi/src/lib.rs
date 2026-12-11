//! U-Boot (coreboot64, UEFI) behind a bzImage header. head.s enters with
//! boot_params; main turns them into a coreboot table at CB, copies
//! U-Boot to its TEXT_BASE and leaves page tables and a GDT in RESV, which
//! U-Boot keeps using. A final crate (pc/, or a machine's own) has shim!
//! name its platform.
#![no_std]
#![allow(unsafe_op_in_unsafe_fn, clippy::missing_safety_doc)]

use core::arch::{asm, global_asm, x86_64::__cpuid};
use core::ptr;

/// The block U-Boot keeps using and the OS never gets: page tables, GDT, saved e820, the platform's own, stack.
pub const RESV: u64 = 0x80_0000;
pub const RESV_SIZE: u64 = 0x10_0000;
/// PML5, PML4, 2 PDPTs, 66 PDs.
const PT_SIZE: u64 = 0x46000;
/// The GDT's descriptor, then the GDT at +0x10.
const GDT_DESC: u64 = RESV + PT_SIZE;
/// Saved: by its magic here psboot-stub knows this shim.
const MAPSAVE: u64 = GDT_DESC + 0x1000;
/// In MAPSAVE's page, after the map: "SHIMTSC1" and the TSC when the shim started, from which psboot-stub counts
/// LoaderTimeInitUSec. [`main`] sets it; a platform that started earlier may put its own start there.
pub const STARTED: u64 = MAPSAVE + 0xff0;
/// "bootargs=" and the loader's command line.
const CMDBUF: u64 = MAPSAVE + 0x1000;
/// psboot.uefi.entry= as UTF-16.
const ONESHOT: u64 = CMDBUF + 0x1000;
/// A UART in RAM that never has input.
const NOUART: u64 = ONESHOT + 0x1000;
/// The platform's environment text, up to a page.
const ENV: u64 = NOUART + 0x1000;
/// Free in RESV, for the platform's hook: its code ([`hook`]), up to [`SCRATCH`].
pub const FREE: u64 = RESV + 0xc0000;
/// The platform's own in RESV, after its hook: what it keeps for the OS to read, such as a log.
pub const SCRATCH: u64 = FREE + 0x1_0000;
pub const SCRATCH_SIZE: u64 = 0x1_0000;
/// What is left above for the stack head.s sets, which U-Boot starts on.
const STACK: u64 = RESV + RESV_SIZE - (SCRATCH + SCRATCH_SIZE);
/// U-Boot's TEXT_BASE, right after RESV.
const UBOOT: u64 = 0x90_0000;
/// The coreboot table.
const CB: u64 = 0x500;
/// COM1's line status register.
const COM1_LSR: u16 = 0x3fd;
const IA32_PAT: u32 = 0x277;

/// struct boot_params (arch/x86/include/uapi/asm/bootparam.h).
pub mod bp {
    pub const ACPI_RSDP_ADDR: u64 = 0x070;
    pub const EXT_RAMDISK_IMAGE: u64 = 0x0c0;
    pub const EXT_RAMDISK_SIZE: u64 = 0x0c4;
    pub const EXT_CMD_LINE_PTR: u64 = 0x0c8;
    /// efi_info.efi_loader_signature.
    pub const EFI_LOADER_SIGNATURE: u64 = 0x1c0;
    pub const E820_ENTRIES: u64 = 0x1e8;
    pub const RAMDISK_IMAGE: u64 = 0x218;
    pub const RAMDISK_SIZE: u64 = 0x21c;
    pub const CMD_LINE_PTR: u64 = 0x228;
    pub const HARDWARE_SUBARCH: u64 = 0x23c;
    pub const E820_TABLE: u64 = 0x2d0;
    /// One of E820_TABLE's, at most E820_MAX: address, size, and at +16 its type.
    pub const E820_ENTRY: u64 = 20;
    pub const E820_MAX: u64 = 128;
    pub const E820_RAM: u32 = 1;
}

/// struct screen_info (include/uapi/linux/screen_info.h), at the start of boot_params.
pub mod si {
    pub const ORIG_VIDEO_IS_VGA: u64 = 0x0f;
    pub const LFB_WIDTH: u64 = 0x12;
    pub const LFB_HEIGHT: u64 = 0x14;
    pub const LFB_DEPTH: u64 = 0x16;
    pub const LFB_BASE: u64 = 0x18;
    pub const LFB_SIZE: u64 = 0x1c;
    pub const LFB_LINELENGTH: u64 = 0x24;
    pub const RED_SIZE: u64 = 0x26;
    pub const RED_POS: u64 = 0x27;
    pub const GREEN_SIZE: u64 = 0x28;
    pub const GREEN_POS: u64 = 0x29;
    pub const BLUE_SIZE: u64 = 0x2a;
    pub const BLUE_POS: u64 = 0x2b;
    pub const RSVD_SIZE: u64 = 0x2c;
    pub const RSVD_POS: u64 = 0x2d;
    pub const CAPABILITIES: u64 = 0x36;
    pub const EXT_LFB_BASE: u64 = 0x3a;
    pub const VIDEO_TYPE_VLFB: u8 = 0x23;
    pub const VIDEO_TYPE_EFI: u8 = 0x70;
    pub const CAPABILITY_64BIT_BASE: u32 = 1 << 1;
}

/// coreboot's table (src/commonlib/include/commonlib/coreboot_tables.h): tags, and memory range types.
mod lb {
    pub const MEMORY: u32 = 0x01;
    pub const SERIAL: u32 = 0x0f;
    pub const FRAMEBUFFER: u32 = 0x12;
    pub const TSC_INFO: u32 = 0x32;
    pub const ACPI_RSDP: u32 = 0x43;
    pub const MEM_RAM: u32 = 1;
    pub const MEM_RESERVED: u32 = 2;
    pub const MEM_ACPI: u32 = 3;
    pub const MEM_UNUSABLE: u32 = 5;
    pub const MEM_TABLE: u32 = 16;
    pub const SERIAL_IO_MAPPED: u32 = 1;
    pub const SERIAL_MEMORY_MAPPED: u32 = 2;
}

/// BDA scratch that U-Boot's preboot and bootcmd read (psboot_defconfig).
pub mod bda {
    /// LoaderEntryOneShot: address, size.
    pub const ONESHOT: u64 = 0x4c0;
    /// "bootargs=...": address, length.
    pub const CMDLINE: u64 = 0x4d0;
    /// The platform's hook, which "go ${hook} <n>" and psboot-stub call, or 0.
    pub const HOOK: u64 = 0x4e0;
    /// The platform's environment text, NUL-terminated, or 0.
    pub const ENV: u64 = 0x4e8;
    /// Its length.
    pub const ENV_LEN: u64 = 0x480;
    /// An EFI application at the start of the initrd: address, size.
    pub const EFI: u64 = 0x4a0;
    /// What follows the ESP image or the EFI application, its initrd: address, size.
    pub const MORE: u64 = 0x4b0;
    /// The ESP image: address, size.
    pub const ESP: u64 = 0x4f0;
    /// The platform's own 16 bytes, for what its hook needs.
    pub const PLATFORM: u64 = 0x490;
}

// Each of the 16-byte slots above on its own (HOOK and ENV share one, 8 bytes each).
const _: () = {
    assert!(MAPSAVE == 0x84_7000, "psboot-stub reads the magic there");
    assert!(MAPSAVE + size_of::<Saved>() as u64 <= STARTED, "psboot-stub reads STARTED");
    assert!(ENV + 0x1000 <= FREE && STACK >= 0x2_0000 && size_of::<E820>() as u64 == bp::E820_ENTRY);
    let s = [bda::ONESHOT, bda::CMDLINE, bda::HOOK, bda::ENV_LEN, bda::EFI, bda::MORE, bda::ESP, bda::PLATFORM];
    let mut i = 0;
    while i < s.len() {
        let mut j = i + 1;
        while j < s.len() {
            assert!(s[i] + 16 <= s[j] || s[j] + 16 <= s[i], "BDA slots overlap");
            j += 1;
        }
        i += 1;
    }
};

global_asm!(
    include_str!("head.s"),
    gdt_desc = const GDT_DESC,
    stack = const RESV + RESV_SIZE,
    uboot = const UBOOT,
    options(att_syntax)
);

#[unsafe(link_section = ".rodata.uboot")]
static UBOOT_BIN: [u8; include_bytes!(env!("UBOOT_BIN")).len()] = *include_bytes!(env!("UBOOT_BIN"));

/// What the machine needs besides a PC's.
#[derive(Default)]
pub struct Platform {
    /// U-Boot environment, "name=value\n" lines, that preboot imports. psboot_defconfig
    /// reads usb=0 (no "usb start") and stall=1 (stop after a bootefi that failed).
    pub env: &'static str,
    /// Called at each step of the boot, by U-Boot's "go" (psboot_defconfig) and by
    /// psboot-stub; from [`hook`], or 0.
    pub hook: u64,
    /// No COM1, whatever its LSR reads.
    pub ram_uart: bool,
    /// The TSC's rate, when U-Boot cannot measure it (no PIT).
    pub tsc_khz: u32,
    /// MMIO to map uncached.
    pub uncached: [u64; 2],
    /// Start and size of RAM the platform filled with ACPI tables the OS keeps.
    pub acpi: [u64; 2],
}

/// A final crate, a staticlib that build.sh links, names its platform function,
/// which gets boot_params: `uboot_shim::shim!(platform);`
#[macro_export]
macro_rules! shim {
    ($platform:expr) => {
        /// Called by head.s with boot_params; returns the CR3 value for U-Boot.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn shim_main(bp: u64) -> u64 {
            unsafe { $crate::main(bp, $platform) }
        }
    };
}

/// A hook, as U-Boot's "go" calls it: argv[1] is the step, "1" to "7", or "0" when nothing booted.
pub type Hook = unsafe extern "C" fn(argc: i32, argv: *const *const u8) -> i64;

/// Copies the code in .text.hook (shim.ld), all that f runs, to FREE, where
/// U-Boot leaves it; f's address there.
pub unsafe fn hook(f: Hook) -> u64 {
    unsafe extern "C" {
        static hook_start: u8;
        static hook_end: u8;
    }
    let (s, e) = (&raw const hook_start, &raw const hook_end);
    ptr::copy(s, FREE as *mut u8, e as usize - s as usize);
    FREE + (f as usize - s as usize) as u64
}

pub unsafe fn rd<T: Copy>(a: u64) -> T {
    ptr::read_unaligned(a as *const T)
}

pub unsafe fn wr<T>(a: u64, v: T) {
    ptr::write_unaligned(a as *mut T, v)
}

unsafe fn inb(port: u16) -> u8 {
    let v;
    asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack));
    v
}

#[derive(Clone, Copy)]
#[repr(C, packed)]
struct E820 {
    addr: u64,
    size: u64,
    ty: u32,
}

#[repr(C)]
struct Saved {
    magic: [u8; 8],
    n: u32,
    map: [E820; bp::E820_MAX as usize],
    rsdp: u64,
}

/// The coreboot table being written.
struct Table {
    len: u64,
    n: u32,
}

impl Table {
    unsafe fn p32(&mut self, v: u32) {
        wr(CB + self.len, v);
        self.len += 4;
    }
    unsafe fn p64(&mut self, v: u64) {
        wr(CB + self.len, v);
        self.len += 8;
    }
    unsafe fn pb(&mut self, v: u8) {
        wr(CB + self.len, v);
        self.len += 1;
    }
    unsafe fn range(&mut self, a: u64, s: u64, ty: u32) {
        if s != 0 {
            self.p64(a);
            self.p64(s);
            self.p32(ty);
        }
    }
    /// RAM [a, e) minus the holes (sorted, apart), which get their own type.
    unsafe fn ram(&mut self, mut a: u64, e: u64, holes: &[(u64, u64, u32)]) {
        for &(ha, he, ty) in holes {
            let (ha, he) = (ha.max(a), he.min(e));
            if ha < he {
                self.range(a, ha - a, 1);
                self.range(ha, he - ha, ty);
                a = he;
            }
        }
        if a < e {
            self.range(a, e - a, 1);
        }
    }
}

unsafe fn ipsum(a: u64, n: u64) -> u32 {
    let mut s = 0u32;
    for i in (0..n & !1).step_by(2) {
        s += rd::<u16>(a + i) as u32;
    }
    if n & 1 != 0 {
        s += rd::<u8>(a + n - 1) as u32;
    }
    s = (s >> 16) + (s & 0xffff);
    s += s >> 16;
    !s & 0xffff
}

unsafe fn find_rsdp() -> u64 {
    (0xe0000..0x100000).step_by(16).find(|&a| rd::<[u8; 8]>(a) == *b"RSD PTR ").unwrap_or(0)
}

/// Identity map of the first 1 TiB in 1 GiB pages. CPUs without them get
/// 2 MiB pages for the first low_gib GiB plus the GiB holding x and y (pt
/// needs 4 + low_gib + 2 pages then). A PML5 sits on top for kernels running
/// LA57. Returns the CR3 value to use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn idmap(pt: *mut u64, low_gib: u64, x: u64, y: u64) -> u64 {
    ptr::write_bytes(pt, 0, (4 + low_gib as usize + 2) * 512);
    let (pml5, pml4, pdpt) = (pt, pt.add(512), pt.add(1024));
    *pml5 = pml4 as u64 | 3;
    *pml4 = pdpt as u64 | 3;
    *pml4.add(1) = pdpt.add(512) as u64 | 3;
    let gib_pages = gib_pages();
    let mut pd = pt.add(2048);
    for g in 0..1024u64 {
        if gib_pages {
            *pdpt.add(g as usize) = g << 30 | 0x83;
        } else if g < low_gib || g == x >> 30 || g == y >> 30 {
            for i in 0..512u64 {
                *pd.add(i as usize) = (g << 30) + (i << 21) + 0x83;
            }
            *pdpt.add(g as usize) = pd as u64 | 3;
            pd = pd.add(512);
        }
    }
    let cr4: u64;
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    if cr4 & 1 << 12 != 0 { pml5 as u64 } else { pml4 as u64 }
}

fn gib_pages() -> bool {
    __cpuid(0x8000_0001).edx & 1 << 26 != 0
}

/// Uncached, for MMIO.
unsafe fn uncached(pt: *mut u64, a: u64) {
    let g = a >> 30;
    if g >= 1024 {
        return;
    }
    let e = pt.add(1024 + g as usize);
    if *e & 0x80 != 0 {
        *e |= 0x18;
    } else if *e & 1 != 0 {
        *((*e & !0xfff) as *mut u64).add((a >> 21 & 511) as usize) |= 0x18;
    }
}

/// Write-combining for the framebuffer [a, a + n), as Linux maps one: in RAM (a GPU's carve-out)
/// U-Boot's console would otherwise stay in the CPU's caches. Its 2 MiB pages get PAT entry 1,
/// which becomes WC as Linux sets it; a 1 GiB page there is split first, into a PD from those
/// that 1 GiB pages leave unused.
unsafe fn write_combining(pt: *mut u64, a: u64, n: u64) {
    let mut spare = pt.add(2048);
    for m in (a & !0x1f_ffff..a + n).step_by(0x20_0000) {
        let g = m >> 30;
        if g >= 1024 {
            return;
        }
        let e = pt.add(1024 + g as usize);
        if *e & 0x80 != 0 {
            for i in 0..512u64 {
                *spare.add(i as usize) = (g << 30) + (i << 21) + 0x83;
            }
            *e = spare as u64 | 3;
            spare = spare.add(512);
        }
        if *e & 1 != 0 {
            *((*e & !0xfff) as *mut u64).add((m >> 21 & 511) as usize) |= 0x8;
        }
    }
    let (lo, hi): (u32, u32);
    asm!("rdmsr", in("ecx") IA32_PAT, out("eax") lo, out("edx") hi, options(nomem, nostack));
    asm!("wrmsr", in("ecx") IA32_PAT, in("eax") lo & !0xff00 | 0x100, in("edx") hi, options(nomem, nostack));
}

/// The loader's command line (cmdline.txt, then the payload's one-shot part) for U-Boot: kernel bootargs (as
/// "bootargs=..." for env import); the last psboot.uefi.entry= also becomes LoaderEntryOneShot.
unsafe fn cmdline(bp: u64) {
    let cl =
        (rd::<u32>(bp + bp::CMD_LINE_PTR) as u64 | (rd::<u32>(bp + bp::EXT_CMD_LINE_PTR) as u64) << 32) as *const u8;
    ptr::copy_nonoverlapping(b"bootargs=".as_ptr(), CMDBUF as *mut u8, 9);
    let cb = (CMDBUF + 9) as *mut u8;
    let mut cn = 0;
    while !cl.is_null() && cn < 2047 && *cl.add(cn) != 0 {
        *cb.add(cn) = *cl.add(cn);
        cn += 1;
    }
    *cb.add(cn) = 0;
    let os = ONESHOT as *mut u16;
    let mut on = 0;
    for a in core::slice::from_raw_parts(cb, cn).split(|&c| c == b' ') {
        if let Some(v) = a.strip_prefix(b"psboot.uefi.entry=") {
            on = v.len().min(255);
            for (i, &c) in v.iter().take(on).enumerate() {
                *os.add(i) = c as u16;
            }
        }
    }
    *os.add(on) = 0;
    wr(bda::CMDLINE, cb as u64);
    wr(bda::CMDLINE + 8, cn as u64);
    wr(bda::ONESHOT, ONESHOT);
    wr(bda::ONESHOT + 8, if on > 0 { (on as u64 + 1) * 2 } else { 0 });
}

/// The end of the PE file at a: its last section or its signature, or 0.
/// Its headers have to be in its first page.
unsafe fn pe_end(a: u64, size: u64) -> u64 {
    let head = size.min(0x1000);
    let pe = rd::<u32>(a + 0x3c) as u64;
    if rd::<u16>(a) != 0x5a4d || pe + 0x108 > head || rd::<u32>(a + pe) != 0x4550 || rd::<u16>(a + pe + 0x18) != 0x20b {
        return 0;
    }
    let (n, opt) = (rd::<u16>(a + pe + 6) as u64, rd::<u16>(a + pe + 0x14) as u64);
    // PE32+: the certificate table, a file offset, is data directory 4.
    let mut end = match opt >= 0x98 {
        true => rd::<u32>(a + pe + 0x18 + 0x90) as u64 + rd::<u32>(a + pe + 0x18 + 0x94) as u64,
        false => 0,
    };
    let sections = a + pe + 0x18 + opt;
    for i in 0..n {
        let s = sections + i * 40;
        if s + 40 - a > head {
            return 0;
        }
        end = end.max(rd::<u32>(s + 20) as u64 + rd::<u32>(s + 16) as u64);
    }
    if end <= size { end } else { 0 }
}

/// The length of the cpio archives (newc) at a, up to their last trailer, or 0.
unsafe fn cpio_len(a: u64, size: u64) -> u64 {
    let hex = |p: u64| (0..8).try_fold(0, |v, i| Some(v << 4 | (rd::<u8>(p + i) as char).to_digit(16)? as u64));
    let (mut off, mut end) = (0, 0);
    while off + 110 <= size && rd::<[u8; 5]>(a + off) == *b"07070" {
        let (Some(len), Some(nlen)) = (hex(a + off + 54), hex(a + off + 94)) else { break };
        let name = a + off + 110;
        off = ((off + 110 + nlen).next_multiple_of(4) + len).next_multiple_of(4);
        if off <= size && nlen == 11 && rd::<[u8; 11]>(name) == *b"TRAILER!!!\0" {
            end = off;
        }
    }
    end
}

/// The end of the ESP image (an MBR, partition 1 of type 0xef) at a, or 0.
unsafe fn esp_end(a: u64) -> u64 {
    if rd::<u16>(a + 510) != 0xaa55 || rd::<u8>(a + 450) != 0xef {
        return 0;
    }
    (rd::<u32>(a + 454) as u64 + rd::<u32>(a + 458) as u64) * 512
}

/// shim!'s: boot_params and the platform function; returns the CR3 value for U-Boot.
pub unsafe fn main(bp: u64, platform: unsafe fn(u64) -> Platform) -> u64 {
    wr(STARTED, *b"SHIMTSC1");
    wr(STARTED + 8, core::arch::x86_64::_rdtsc());
    cmdline(bp);
    ptr::copy(UBOOT_BIN.as_ptr(), UBOOT as *mut u8, UBOOT_BIN.len());

    // The map to hand on. A warm reboot through an EFI-booted kernel brings
    // U-Boot's own map ("EL64" = booted via EFI), so reuse the first one seen,
    // also in boot_params for the platform: a block it takes from U-Boot's map
    // can be where U-Boot relocates itself in the first one. Its RSDP too:
    // U-Boot's may lie in the platform's ACPI block, which the first map calls
    // RAM, so the next kernel would find it overwritten.
    let sv = MAPSAVE as *mut Saved;
    if rd::<[u8; 4]>(bp + bp::EFI_LOADER_SIGNATURE) != *b"EL64" || (*sv).magic != *b"SHIMMAP1" {
        let n = (rd::<u8>(bp + bp::E820_ENTRIES) as usize).min(bp::E820_MAX as usize);
        ptr::write_bytes(sv, 0, 1);
        ptr::copy((bp + bp::E820_TABLE) as *const E820, (*sv).map.as_mut_ptr(), n);
        (*sv).n = n as u32;
        (*sv).rsdp = rd::<u64>(bp + bp::ACPI_RSDP_ADDR);
        (*sv).magic = *b"SHIMMAP1";
    } else {
        let n = ((*sv).n as usize).min(bp::E820_MAX as usize);
        ptr::copy((*sv).map.as_ptr(), (bp + bp::E820_TABLE) as *mut E820, n);
        wr(bp + bp::E820_ENTRIES, n as u8);
        // A map saved by an older shim has no RSDP after it.
        if (1..1 << 32).contains(&(*sv).rsdp) && rd::<[u8; 8]>((*sv).rsdp) == *b"RSD PTR " {
            wr(bp + bp::ACPI_RSDP_ADDR, (*sv).rsdp);
        }
    }
    let map = &(&(*sv).map)[..((*sv).n as usize).min(bp::E820_MAX as usize)];

    let rdsz = rd::<u32>(bp + bp::RAMDISK_SIZE) as u64 | (rd::<u32>(bp + bp::EXT_RAMDISK_SIZE) as u64) << 32;
    let rda = match rdsz {
        0 => 0,
        _ => rd::<u32>(bp + bp::RAMDISK_IMAGE) as u64 | (rd::<u32>(bp + bp::EXT_RAMDISK_IMAGE) as u64) << 32,
    };
    // The initrd is an EFI application (a UKI, or a kernel with its initramfs
    // after it) or an ESP image; what follows either is the application's
    // initrd or goes after the ESP's initrd.img. A cpio the loader put
    // in front (its files for the OS) goes behind.
    // head.s maps only the first 4 GiB here without 1 GiB pages.
    if rdsz >= 512 && (gib_pages() || rda + rdsz <= 1 << 32) {
        let pre = cpio_len(rda, rdsz);
        if pre != 0 && pre + 512 <= rdsz && (pe_end(rda + pre, rdsz - pre) != 0 || esp_end(rda + pre) != 0) {
            core::slice::from_raw_parts_mut(rda as *mut u8, rdsz as usize).rotate_left(pre as usize);
        }
    }
    let seen = rdsz >= 512 && (gib_pages() || rda + 0x1000 <= 1 << 32);
    let (efi, esp_end) = match seen {
        false => (0, 0),
        true => (pe_end(rda, rdsz), esp_end(rda)),
    };
    let end = if efi != 0 { efi } else { esp_end };
    wr(bda::EFI, if efi != 0 { rda } else { 0 });
    wr(bda::EFI + 8, efi);
    wr(bda::ESP, if efi != 0 { 0 } else { rda });
    wr(bda::ESP + 8, if efi != 0 { 0 } else { rdsz });
    let more = end != 0 && end < rdsz;
    wr(bda::MORE, if more { rda + end } else { 0 });
    wr(bda::MORE + 8, if more { rdsz - end } else { 0 });
    let p = platform(bp);
    wr(bda::HOOK, p.hook);
    let n = p.env.len().min(0xfff);
    ptr::copy(p.env.as_ptr(), ENV as *mut u8, n);
    wr(ENV + n as u64, 0u8);
    wr(bda::ENV, if n != 0 { ENV } else { 0 });
    wr(bda::ENV_LEN, n as u64);
    // Out of U-Boot's RAM.
    let esp = ((rda & !0xfff), (rda + rdsz + 0xfff) & !0xfff, lb::MEM_RESERVED);
    let acpi = (p.acpi[0], p.acpi[0] + p.acpi[1], lb::MEM_ACPI);
    let (mut holes, mut nh) = ([(0u64, 0u64, 0u32); 3], 0);
    for h in [(RESV, RESV + RESV_SIZE, lb::MEM_TABLE), esp, acpi] {
        if h.0 < h.1 && holes[..nh].iter().all(|o| h.1 <= o.0 || h.0 >= o.1) {
            holes[nh] = h;
            nh += 1;
        }
    }
    let holes = &mut holes[..nh];
    holes.sort_unstable_by_key(|h| h.0);

    let mut t = Table { len: 24, n: 0 };
    let rec = t.len;
    t.p32(lb::MEMORY);
    t.p32(0);
    for e in map {
        let (a, s) = (e.addr, e.size);
        // E820's types up to 5 are coreboot's too.
        match e.ty {
            lb::MEM_RAM => t.ram(a, a + s, holes),
            ty @ 0..=lb::MEM_UNUSABLE => t.range(a, s, ty),
            _ => t.range(a, s, lb::MEM_RESERVED),
        }
    }
    wr(CB + rec + 4, (t.len - rec) as u32);
    t.n += 1;
    // No COM1: its LSR reads 0xff, which U-Boot takes as a
    // key press that stops autoboot. Give U-Boot a UART in RAM that never has
    // input: LSR (+20) says the transmitter is empty.
    ptr::write_bytes(NOUART as *mut u8, 0, 32);
    wr(NOUART + 20, 0x60u32);
    let (kind, base, width) = match p.ram_uart || inb(COM1_LSR) == 0xff {
        true => (lb::SERIAL_MEMORY_MAPPED, NOUART, 4),
        false => (lb::SERIAL_IO_MAPPED, COM1_LSR as u64 - 5, 1),
    };
    for v in [lb::SERIAL, 32, kind, base as u32, 115200, width, 1843200, 0] {
        t.p32(v);
    }
    t.n += 1;
    let rsdp = match rd::<u64>(bp + bp::ACPI_RSDP_ADDR) {
        0 => find_rsdp(),
        a => a,
    };
    if rsdp != 0 {
        t.p32(lb::ACPI_RSDP);
        t.p32(16);
        t.p64(rsdp);
        t.n += 1;
    }
    if p.tsc_khz != 0 {
        t.p32(lb::TSC_INFO);
        t.p32(12);
        t.p32(p.tsc_khz);
        t.n += 1;
    }
    // A VESA or EFI GOP framebuffer.
    let mut fb = (0, 0);
    if matches!(rd::<u8>(bp + si::ORIG_VIDEO_IS_VGA), si::VIDEO_TYPE_VLFB | si::VIDEO_TYPE_EFI) {
        let size = rd::<u16>(bp + si::LFB_LINELENGTH) as u64 * rd::<u16>(bp + si::LFB_HEIGHT) as u64;
        fb = (rd::<u32>(bp + si::LFB_BASE) as u64, size);
        if rd::<u32>(bp + si::CAPABILITIES) & si::CAPABILITY_64BIT_BASE != 0 {
            fb.0 |= (rd::<u32>(bp + si::EXT_LFB_BASE) as u64) << 32;
        }
        t.p32(lb::FRAMEBUFFER);
        t.p32(40);
        t.p64(fb.0);
        for o in [si::LFB_WIDTH, si::LFB_HEIGHT, si::LFB_LINELENGTH] {
            t.p32(rd::<u16>(bp + o) as u32);
        }
        let (red, green, blue, rsvd) = (si::RED_POS, si::GREEN_POS, si::BLUE_POS, si::RSVD_POS);
        let (r, g, b, x) = (si::RED_SIZE, si::GREEN_SIZE, si::BLUE_SIZE, si::RSVD_SIZE);
        for o in [si::LFB_DEPTH, red, r, green, g, blue, b, rsvd, x] {
            t.pb(rd::<u8>(bp + o));
        }
        for _ in 0..3 {
            t.pb(0);
        }
        t.n += 1;
    }
    wr(CB, *b"LBIO");
    wr(CB + 4, 24u32);
    wr(CB + 12, (t.len - 24) as u32);
    wr(CB + 20, t.n);
    wr(CB + 16, ipsum(CB + 24, t.len - 24));
    wr(CB + 8, 0u32);
    wr(CB + 8, ipsum(CB, 24));

    let pt = RESV as *mut u64;
    let cr3 = idmap(pt, 64, p.uncached[0], p.uncached[1]);
    for a in p.uncached.into_iter().filter(|&a| a != 0) {
        uncached(pt, a);
    }
    if fb.0 != 0 && fb.1 != 0 {
        write_combining(pt, fb.0, fb.1);
    }
    let gdt = (GDT_DESC + 0x10) as *mut u64;
    *gdt.add(2) = 0x00cf9b000000ffff;
    *gdt.add(3) = 0x00cf93000000ffff;
    *gdt.add(4) = 0x00cf93000000ffff;
    *gdt.add(9) = 0x00af9b000000ffff;
    wr(GDT_DESC, (12 * 8 - 1) as u16);
    wr(GDT_DESC + 2, gdt as u64);
    cr3
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        unsafe { asm!("hlt") };
    }
}
