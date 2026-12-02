// boot_params -> coreboot table at 0x500, U-Boot to its TEXT_BASE, page tables
// and GDT in a reserved block at RESV that U-Boot keeps using.
typedef unsigned char u8; typedef unsigned short u16; typedef unsigned int u32; typedef unsigned long u64;
#include "layout.h"
#define CB 0x500UL
#define BP(o, t) (*(t *)(bp + (o)))

struct e820 { u64 addr, size; u32 type; } __attribute__((packed));
struct saved { char magic[8]; u32 n; struct e820 map[128]; };

static void *mmove(void *d, const void *s, u64 n) {
  u8 *dp = d; const u8 *sp = s;
  if (dp < sp) while (n--) *dp++ = *sp++; else { dp += n; sp += n; while (n--) *--dp = *--sp; }
  return d;
}
static void zero(void *d, u64 n) { u8 *p = d; while (n--) *p++ = 0; }
static int same(const void *a, const char *b, int n) { const u8 *p = a; for (int i = 0; i < n; i++) if (p[i] != (u8)b[i]) return 0; return 1; }
static u16 ipsum(const void *p, u32 n) {
  const u16 *w = p; u32 s = 0;
  for (; n > 1; n -= 2) s += *w++;
  if (n) s += *(const u8 *)w;
  s = (s >> 16) + (s & 0xffff); s += s >> 16;
  return ~s & 0xffff;
}

static u8 *t; static u32 len, nrec;
static void p32(u32 v) { *(u32 *)(t + len) = v; len += 4; }
static void p64(u64 v) { *(u64 *)(t + len) = v; len += 8; }
static void pb(u8 v) { t[len++] = v; }
static void range(u64 a, u64 s, u32 ty) { if (s) { p64(a); p64(s); p32(ty); } }

// RAM [a, e) minus the holes (sorted, no overlap), which get their own type.
static struct { u64 a, e; u32 ty; } hole[2]; static int nholes;
static void ram(u64 a, u64 e) {
  for (int i = 0; i < nholes && a < e; i++) {
    u64 ha = hole[i].a > a ? hole[i].a : a, he = hole[i].e < e ? hole[i].e : e;
    if (ha >= he) continue;
    range(a, ha - a, 1); range(ha, he - ha, hole[i].ty); a = he;
  }
  if (a < e) range(a, e - a, 1);
}

static u64 find_rsdp(void) {
  for (u64 a = 0xe0000; a < 0x100000; a += 16) if (same((void *)a, "RSD PTR ", 8)) return a;
  return 0;
}

// Identity map of the first 1 TiB in 1 GiB pages. CPUs without them get
// 2 MiB pages for the first low_gib GiB plus the GiB holding x and y (pt
// needs 4 + low_gib + 2 pages then). A PML5 sits on top for kernels running
// LA57. Returns the CR3 value to use.
u64 idmap(u64 *pt, u64 low_gib, u64 x, u64 y) {
  zero(pt, (4 + low_gib + 2) * 4096);
  u64 *pml5 = pt, *pml4 = pt + 512, *pdpt = pt + 1024, *pd = pt + 2048;
  pml5[0] = (u64)pml4 | 3; pml4[0] = (u64)pdpt | 3; pml4[1] = (u64)(pdpt + 512) | 3;
  u32 a = 0x80000001, b, c, d; __asm__("cpuid" : "+a"(a), "=b"(b), "=c"(c), "=d"(d));
  if (d & (1u << 26)) for (u64 g = 0; g < 1024; g++) pdpt[g] = (g << 30) | 0x83;
  else
    for (u64 g = 0; g < 1024; g++) {
      if (g >= low_gib && g != x >> 30 && g != y >> 30) continue;
      for (u64 i = 0; i < 512; i++) pd[i] = (g << 30) + (i << 21) + 0x83;
      pdpt[g] = (u64)pd | 3; pd += 512;
    }
  u64 cr4; __asm__ volatile("mov %%cr4, %0" : "=r"(cr4));
  return (cr4 & (1 << 12)) ? (u64)pml5 : (u64)pml4;
}

// The loader's command line (cmdline.txt, then the payload's one-shot part)
// for U-Boot: kernel bootargs (as "bootargs=..." for env import) and the
// LoaderCmdline variable; the last ps5boot.entry= also becomes
// LoaderEntryOneShot. Pointers and sizes go to 0x4c0..0x4df (BDA scratch).
static void cmdline(u8 *bp) {
  u8 *cl = (u8 *)(BP(0x228, u32) | (u64)BP(0x0c8, u32) << 32), *cb = (u8 *)CMDBUF + 9;
  mmove(cb - 9, "bootargs=", 9);
  u16 *os = (u16 *)ONESHOT;
  u64 cn = 0, on = 0;
  if (cl) while (cn < 2047 && cl[cn]) { cb[cn] = cl[cn]; cn++; }
  cb[cn] = 0;
  for (u64 i = 0; i < cn; i++)
    if ((!i || cb[i - 1] == ' ') && same(cb + i, "ps5boot.entry=", 14))
      for (i += 14, on = 0; i < cn && cb[i] != ' ' && on < 255; i++) os[on++] = cb[i];
  os[on] = 0;
  *(u64 *)0x4d0 = (u64)cb; *(u64 *)0x4d8 = cn;
  *(u64 *)0x4c0 = ONESHOT; *(u64 *)0x4c8 = on ? (on + 1) * 2 : 0;
}

u64 shim_main(u8 *bp, u8 *ub, u8 *ub_end) {
  cmdline(bp);
  mmove((void *)UBOOT, ub, ub_end - ub);

  // The map to hand on. A warm reboot through an EFI-booted kernel brings
  // U-Boot's own map ("EL64" = booted via EFI), so reuse the first one seen.
  struct saved *sv = (void *)MAPSAVE;
  u32 n = BP(0x1e8, u8);
  struct e820 *m = (void *)(bp + 0x2d0);
  int efi = same(bp + 0x1c0, "EL64", 4);
  if (efi && same(sv->magic, "SHIMMAP1", 8)) { n = sv->n; m = sv->map; }
  else { zero(sv, sizeof *sv); mmove(sv->map, m, n * sizeof *m); sv->n = n; mmove(sv->magic, "SHIMMAP1", 8); m = sv->map; }

  // An initrd is an ESP image for U-Boot (bootcmd reads 0x4f0, a BDA
  // scratch area): keep it out of U-Boot's RAM.
  u64 rd = BP(0x218, u32) | (u64)BP(0x0c0, u32) << 32, rdsz = BP(0x21c, u32) | (u64)BP(0x0c4, u32) << 32;
  if (!rdsz) rd = 0;
  *(u64 *)0x4f0 = rd; *(u64 *)0x4f8 = rdsz;
  *(u32 *)0x4e8 = BP(0x23c, u32) == 5;  // U-Boot preboot: PS5 (no USB start, no delay)
  nholes = 0;
  u64 rda = rd & ~0xfffUL, rde = (rd + rdsz + 0xfff) & ~0xfffUL;
  if (rdsz && rde <= RESV) hole[nholes++] = (typeof(hole[0])){rda, rde, 2};
  hole[nholes++] = (typeof(hole[0])){RESV, RESV + RESV_SIZE, 16};
  if (rdsz && rda >= RESV + RESV_SIZE) hole[nholes++] = (typeof(hole[0])){rda, rde, 2};

  t = (u8 *)CB; len = 24; nrec = 0;
  u32 rec = len; p32(1); p32(0);
  for (u32 i = 0; i < n; i++) {
    u64 a = m[i].addr, e = a + m[i].size; u32 ty = m[i].type > 4 && m[i].type != 5 ? 2 : m[i].type;
    if (ty == 1) ram(a, e); else range(a, e - a, ty);
  }
  *(u32 *)(t + rec + 4) = len - rec; nrec++;
  p32(0xf); p32(32); p32(1); p32(0x3f8); p32(115200); p32(1); p32(1843200); p32(0); nrec++;
  u64 rsdp = BP(0x070, u64); if (!rsdp) rsdp = find_rsdp();
  if (rsdp) { p32(0x43); p32(16); p64(rsdp); nrec++; }
  if (BP(0x23c, u32) == 5) { p32(0x32); p32(12); p32(1596300); nrec++; }  // PS5: no PIT
  u8 vt = BP(0x0f, u8);
  if (vt == 0x23 || vt == 0x70) {  // VESA LFB or EFI GOP
    u64 fb = BP(0x18, u32); if (BP(0x36, u32) & 2) fb |= (u64)BP(0x3a, u32) << 32;
    p32(0x12); p32(40); p64(fb); p32(BP(0x12, u16)); p32(BP(0x14, u16)); p32(BP(0x24, u16));
    pb(BP(0x16, u8)); pb(BP(0x27, u8)); pb(BP(0x26, u8)); pb(BP(0x29, u8)); pb(BP(0x28, u8));
    pb(BP(0x2b, u8)); pb(BP(0x2a, u8)); pb(BP(0x2d, u8)); pb(BP(0x2c, u8)); pb(0); pb(0); pb(0); nrec++;
  }
  mmove(t, "LBIO", 4);
  *(u32 *)(t + 4) = 24; *(u32 *)(t + 12) = len - 24; *(u32 *)(t + 20) = nrec;
  *(u32 *)(t + 16) = ipsum(t + 24, len - 24);
  *(u32 *)(t + 8) = 0; *(u32 *)(t + 8) = ipsum(t, 24);

  u64 *pt = (u64 *)RESV;
  u64 cr3 = idmap(pt, 64, 0, 0);
  u64 *gdt = (u64 *)(GDT_DESC + 0x10);
  gdt[2] = 0x00cf9b000000ffffUL; gdt[3] = 0x00cf93000000ffffUL; gdt[4] = gdt[3]; gdt[9] = 0x00af9b000000ffffUL;
  *(u16 *)GDT_DESC = 12 * 8 - 1; *(u64 *)(GDT_DESC + 2) = (u64)gdt;
  return cr3;
}
