//! U-Boot (coreboot64, UEFI) behind a bzImage header. head.s enters with
//! boot_params; shim_main turns them into a coreboot table at CB, copies
//! U-Boot to its TEXT_BASE and leaves page tables and a GDT in RESV, which
//! U-Boot keeps using.
#![no_std]
#![allow(unsafe_op_in_unsafe_fn, clippy::missing_safety_doc)]

use core::arch::{asm, global_asm, x86_64::__cpuid};
use core::ptr;

#[cfg(feature = "ps5")]
mod ps5;

/// The block U-Boot keeps using: page tables, GDT, saved e820, stack.
const RESV: u64 = 0x80_0000;
const RESV_SIZE: u64 = 0x10_0000;
/// PML5, PML4, 2 PDPTs, 66 PDs.
const PT_SIZE: u64 = 0x46000;
/// The GDT's descriptor, then the GDT at +0x10.
const GDT_DESC: u64 = RESV + PT_SIZE;
const MAPSAVE: u64 = GDT_DESC + 0x1000;
/// "bootargs=" and the loader's command line.
const CMDBUF: u64 = MAPSAVE + 0x1000;
/// psboot.uefi.entry= as UTF-16.
const ONESHOT: u64 = CMDBUF + 0x1000;
/// A UART in RAM that never has input.
const NOUART: u64 = ONESHOT + 0x1000;
/// Free in RESV, for a platform's code that U-Boot runs.
#[cfg_attr(not(feature = "ps5"), allow(dead_code))]
const FREE: u64 = RESV + 0xc0000;
/// U-Boot's TEXT_BASE, right after RESV.
const UBOOT: u64 = 0x90_0000;
/// The coreboot table.
const CB: u64 = 0x500;

/// BDA scratch that U-Boot's preboot and bootcmd read (psboot_defconfig).
mod bda {
    /// LoaderEntryOneShot: address, size.
    pub const ONESHOT: u64 = 0x4c0;
    /// "bootargs=...": address, length.
    pub const CMDLINE: u64 = 0x4d0;
    /// The address that "go ${led} <n>" calls, or 0.
    pub const LED: u64 = 0x4e0;
    /// 1: U-Boot's preboot for the PS5.
    pub const PS5: u64 = 0x4e8;
    /// An EFI application at the start of the initrd: address, size.
    pub const EFI: u64 = 0x4a0;
    /// What follows the ESP image or the EFI application, its initrd: address, size.
    pub const MORE: u64 = 0x4b0;
    /// The ESP image: address, size.
    pub const ESP: u64 = 0x4f0;
    /// The PS5's Salina doorbell and mailbox, for icc_led (ps5.rs).
    #[cfg_attr(not(feature = "ps5"), allow(dead_code))]
    pub const SALINA: u64 = 0x490;
}

// Each of the 16-byte slots above on its own (LED and PS5 share one, 8 bytes each).
const _: () = {
    let s = [bda::ONESHOT, bda::CMDLINE, bda::LED, bda::EFI, bda::MORE, bda::ESP, bda::SALINA];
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

/// What the machine needs besides a PC's (ps5.rs).
#[derive(Default)]
struct Platform {
    /// U-Boot's preboot for the PS5: no USB start, no boot delay, no stdin.
    ps5: bool,
    /// No COM1, whatever its LSR reads.
    ram_uart: bool,
    /// The TSC's rate, when U-Boot cannot measure it (no PIT).
    tsc_khz: u32,
    /// MMIO to map uncached.
    uncached: [u64; 2],
}

#[cfg(feature = "ps5")]
use ps5::platform;
#[cfg(not(feature = "ps5"))]
unsafe fn platform(_bp: u64) -> Platform {
    Platform::default()
}

unsafe fn rd<T: Copy>(a: u64) -> T {
    ptr::read_unaligned(a as *const T)
}

unsafe fn wr<T>(a: u64, v: T) {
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
    map: [E820; 128],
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

/// The loader's command line (cmdline.txt, then the payload's one-shot part)
/// for U-Boot: kernel bootargs (as "bootargs=..." for env import) and the
/// LoaderCmdline variable; the last psboot.uefi.entry= also becomes
/// LoaderEntryOneShot.
unsafe fn cmdline(bp: u64) {
    let cl = (rd::<u32>(bp + 0x228) as u64 | (rd::<u32>(bp + 0xc8) as u64) << 32) as *const u8;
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

/// Called by head.s with boot_params; returns the CR3 value for U-Boot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shim_main(bp: u64) -> u64 {
    cmdline(bp);
    ptr::copy(UBOOT_BIN.as_ptr(), UBOOT as *mut u8, UBOOT_BIN.len());

    // The map to hand on. A warm reboot through an EFI-booted kernel brings
    // U-Boot's own map ("EL64" = booted via EFI), so reuse the first one seen.
    let sv = MAPSAVE as *mut Saved;
    if rd::<[u8; 4]>(bp + 0x1c0) != *b"EL64" || (*sv).magic != *b"SHIMMAP1" {
        let n = (rd::<u8>(bp + 0x1e8) as usize).min(128);
        ptr::write_bytes(sv, 0, 1);
        ptr::copy((bp + 0x2d0) as *const E820, (*sv).map.as_mut_ptr(), n);
        (*sv).n = n as u32;
        (*sv).magic = *b"SHIMMAP1";
    }
    let map = &(&(*sv).map)[..((*sv).n as usize).min(128)];

    let rdsz = rd::<u32>(bp + 0x21c) as u64 | (rd::<u32>(bp + 0xc4) as u64) << 32;
    let rda = if rdsz == 0 { 0 } else { rd::<u32>(bp + 0x218) as u64 | (rd::<u32>(bp + 0xc0) as u64) << 32 };
    // The initrd is an EFI application (a UKI, or a kernel with its initramfs
    // after it) or an ESP image; what follows either is the application's
    // initrd or goes after the ESP's initrd.img. The PS5 loader's cpio
    // (connection.json, the Pro's GPU firmware) is in front: it goes behind.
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
    wr(bda::LED, 0u64);
    let p = platform(bp);
    wr(bda::PS5, p.ps5 as u32);
    // Out of U-Boot's RAM.
    let (esp, resv) = (((rda & !0xfff), (rda + rdsz + 0xfff) & !0xfff, 2), (RESV, RESV + RESV_SIZE, 16));
    let holes: &[_] = match rdsz {
        0 => &[resv],
        _ if esp.1 <= RESV => &[esp, resv],
        _ if esp.0 >= RESV + RESV_SIZE => &[resv, esp],
        _ => &[resv],
    };

    let mut t = Table { len: 24, n: 0 };
    let rec = t.len;
    t.p32(1);
    t.p32(0);
    for e in map {
        let (a, s) = (e.addr, e.size);
        match e.ty {
            1 => t.ram(a, a + s, holes),
            ty @ 0..=5 => t.range(a, s, ty),
            _ => t.range(a, s, 2),
        }
    }
    wr(CB + rec + 4, (t.len - rec) as u32);
    t.n += 1;
    // No COM1 (never on the PS5): its LSR reads 0xff, which U-Boot takes as a
    // key press that stops autoboot. Give U-Boot a UART in RAM that never has
    // input: LSR (+20) says the transmitter is empty.
    ptr::write_bytes(NOUART as *mut u8, 0, 32);
    wr(NOUART + 20, 0x60u32);
    let (kind, base, width) = if p.ram_uart || inb(0x3fd) == 0xff { (2, NOUART, 4) } else { (1, 0x3f8, 1) };
    for v in [0xf, 32, kind, base as u32, 115200, width, 1843200, 0] {
        t.p32(v);
    }
    t.n += 1;
    let rsdp = match rd::<u64>(bp + 0x70) {
        0 => find_rsdp(),
        a => a,
    };
    if rsdp != 0 {
        t.p32(0x43);
        t.p32(16);
        t.p64(rsdp);
        t.n += 1;
    }
    if p.tsc_khz != 0 {
        t.p32(0x32);
        t.p32(12);
        t.p32(p.tsc_khz);
        t.n += 1;
    }
    // A VESA or EFI GOP framebuffer.
    if matches!(rd::<u8>(bp + 0x0f), 0x23 | 0x70) {
        let mut fb = rd::<u32>(bp + 0x18) as u64;
        if rd::<u32>(bp + 0x36) & 2 != 0 {
            fb |= (rd::<u32>(bp + 0x3a) as u64) << 32;
        }
        t.p32(0x12);
        t.p32(40);
        t.p64(fb);
        for o in [0x12, 0x14, 0x24] {
            t.p32(rd::<u16>(bp + o) as u32);
        }
        for o in [0x16, 0x27, 0x26, 0x29, 0x28, 0x2b, 0x2a, 0x2d, 0x2c] {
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
