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

// uboot.stop=<where> with uboot.icc=<BAR2>,<BAR4> of the PS5's Salina
// (104d:9107): there the PS5 reboots into its own OS, the only sign a PS5
// gives before the OS draws a picture. Where, in order: shim (before U-Boot),
// uboot (its preboot), esp (ESP mapped), efi (EFI set up by setenv -e),
// vmlinuz (kernel loaded), bootefi (all loaded), fallback (no bootefi ran),
// bootcmd (autoboot started). U-Boot also sets the power LED on its way
// (icc_led). 0x4a0: ICC doorbell, 0x4a8: ICC mailbox, 0x4b0: the stop,
// 0x4b8 and 0x4e0: icc_reboot and icc_led at ICC_FN, for U-Boot's go.
#define ICC_DB 0x4a0
#define ICC_MB 0x4a8
#define ICC_STOP 0x4b0
#define ICC_GO 0x4b8
#define ICC __attribute__((section(".text.icc"), noinline))
#define R8(a) (*(volatile u8 *)(a))
#define R16(a) (*(volatile u16 *)(a))
#define R32(a) (*(volatile u32 *)(a))

static ICC u64 rdtsc(void) { u32 lo, hi; __asm__ volatile("rdtsc" : "=a"(lo), "=d"(hi)); return lo | (u64)hi << 32; }
static ICC void icc_ms(u64 ms) { u64 t = rdtsc(); while (rdtsc() - t < ms * 1596300) __asm__ volatile("pause"); }

// Takes what the controller sent (it waits for that); 1 for a reply.
static ICC int icc_take(u64 db, u64 mb) {
  u32 st = R32(db + 0x14);
  if (!st && R16(mb + 0xff0)) st = 1;
  if (!st) return 0;
  R32(db + 0x14) = st;
  if (!(st & 1)) return 0;
  u16 type = R16(mb + 0x800 + 2);
  R16(mb + 0xff0) = 0; R16(mb + 0xff4) = 1; R32(db + 4) = 2;
  return (type & 0x4000) != 0;
}

// A query: service, type, then n data bytes; waits up to 2 s for the reply
// when asked to.
static ICC void icc_send(u64 db, u64 mb, u16 id, u8 svc, u16 type, const u8 *d, u32 n, int wait) {
  u8 m[64];
  u32 l = 12 + n < 32 ? 32 : 12 + n;
  for (u32 i = 0; i < l; i++) ((volatile u8 *)m)[i] = 0;
  m[0] = 0x42; m[1] = svc; m[2] = type; m[3] = type >> 8; m[4] = 3; m[6] = id; m[7] = id >> 8; m[8] = l;
  for (u32 i = 0; i < n; i++) ((volatile u8 *)m)[12 + i] = d[i];
  u16 sum = 0;
  for (u32 i = 0; i < l; i++) sum += m[i];
  m[10] = sum; m[11] = sum >> 8;
  R16(mb + 0x7f4) = 0;
  for (u32 i = 0; i < l; i++) R8(mb + i) = m[i];
  R16(mb + 0x7f0) = 1;
  R32(db + 4) = 1;
  for (int t = 0; wait && t < 2000 && !icc_take(db, mb); t++) icc_ms(1);
}

// What Linux's icc_power_reboot sends: clear the CPU info bits, then reboot.
ICC void icc_reboot(void) {
  __asm__ volatile("cli");
  u64 db = *(u64 *)ICC_DB, mb = *(u64 *)ICC_MB;
  u8 d[5] = {0, 0, 0, 0, 0};
  for (int t = 0; t < 20; t++) { icc_take(db, mb); icc_ms(1); }
  icc_send(db, mb, 0x7001, 2, 0x10, d, 5, 1);
  d[0] = 1;
  icc_send(db, mb, 0x7002, 2, 0x10, d, 5, 1);
  d[0] = 0; d[1] = 1; d[2] = 2; d[3] = 0; d[4] = 1;  // reboot, depth 2, hand 1
  icc_send(db, mb, 0x7003, 4, 1, d, 5, 0);
  for (;;) __asm__ volatile("hlt");
}

// U-Boot's "go ${led} <1..7>": the power LED's blue (1), white (2) and
// orange (4) on or off, as Linux's ps5_led_set_raw.
ICC long icc_led(int argc, char **argv) {
  u64 db = *(u64 *)ICC_DB, mb = *(u64 *)ICC_MB;
  u32 c = argc > 1 ? argv[1][0] - '0' : 0;
  u8 d[25];
  d[0] = 3; d[1] = d[2] = d[3] = 0;
  for (u32 i = 0; i < 3; i++) {
    u8 *z = d + 4 + 7 * i;
    z[0] = 0x10 + i; z[1] = 1; z[2] = 2; z[3] = c & (1 << i) ? 0xff : 0; z[4] = 5; z[5] = c ? 3 : 4; z[6] = 0;
  }
  for (int t = 0; t < 5; t++) { icc_take(db, mb); icc_ms(1); }
  icc_send(db, mb, 0x7010 + c, 9, 0x20, d, 25, 1);
  return 0;
}
extern u8 icc_start[], icc_end[];

// Uncached, for the ICC registers.
static void uncached(u64 *pt, u64 a) {
  u64 *pdpt = pt + 1024, g = a >> 30;
  if (g >= 1024) return;
  if (pdpt[g] & 0x80) pdpt[g] |= 0x18;
  else if (pdpt[g] & 1) ((u64 *)(pdpt[g] & ~0xfffUL))[(a >> 21) & 511] |= 0x18;
}

static u64 hex(const u8 *s, u64 *i, u64 n) {
  u64 v = 0;
  if (*i + 1 < n && s[*i] == '0' && (s[*i + 1] | 0x20) == 'x') *i += 2;
  for (; *i < n; (*i)++) {
    u8 c = s[*i] | 0x20, d = c >= '0' && c <= '9' ? c - '0' : c >= 'a' && c <= 'f' ? c - 'a' + 10 : 16;
    if (d > 15) break;
    v = v * 16 + d;
  }
  return v;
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
  *(u64 *)ICC_DB = *(u64 *)ICC_MB = *(u64 *)ICC_STOP = *(u64 *)ICC_GO = *(u64 *)0x4e0 = 0;
  u32 stop = 0;
  for (u64 i = 0; i < cn; i++) {
    if (i && cb[i - 1] != ' ') continue;
    if (same(cb + i, "uboot.icc=", 10)) {
      i += 10; *(u64 *)ICC_DB = hex(cb, &i, cn) + 0x108000;
      if (i < cn && cb[i] == ',') { i++; *(u64 *)ICC_MB = hex(cb, &i, cn); }
    } else if (same(cb + i, "uboot.stop=", 11)) {
      i += 11;
      // One string: an array of pointers would need relocating.
      const char *at = "shim uboot esp efi vmlinuz bootefi fallback bootcmd ";
      for (u32 k = 1; *at; k++) {
        u64 l = 0;
        while (at[l] != ' ') l++;
        if (same(cb + i, at, l) && (i + l == cn || cb[i + l] == ' ')) stop = k;
        at += l + 1;
      }
    }
  }
  if (*(u64 *)ICC_MB) {
    *(u32 *)ICC_STOP = stop;
    mmove((void *)ICC_FN, icc_start, icc_end - icc_start);
    *(u64 *)ICC_GO = ICC_FN + ((u8 *)icc_reboot - icc_start);
    *(u64 *)0x4e0 = ICC_FN + ((u8 *)icc_led - icc_start);
  }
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
  // No COM1 (never on the PS5): its LSR reads 0xff, which U-Boot takes as a key
  // press that stops autoboot. Give U-Boot a UART in RAM that never has input.
  u8 lsr; __asm__ volatile("inb %w1, %0" : "=a"(lsr) : "Nd"(0x3fd));
  u32 *nu = (u32 *)NOUART; zero(nu, 32); nu[5] = 0x60;  // LSR: transmitter empty
  if (lsr == 0xff || BP(0x23c, u32) == 5) { p32(0xf); p32(32); p32(2); p32(NOUART); p32(115200); p32(4); p32(1843200); p32(0); }
  else { p32(0xf); p32(32); p32(1); p32(0x3f8); p32(115200); p32(1); p32(1843200); p32(0); }
  nrec++;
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
  u64 db = *(u64 *)ICC_DB, mb = *(u64 *)ICC_MB;
  u64 cr3 = idmap(pt, 64, db, mb);
  if (mb) { uncached(pt, db); uncached(pt, mb); }
  u64 *gdt = (u64 *)(GDT_DESC + 0x10);
  gdt[2] = 0x00cf9b000000ffffUL; gdt[3] = 0x00cf93000000ffffUL; gdt[4] = gdt[3]; gdt[9] = 0x00af9b000000ffffUL;
  *(u16 *)GDT_DESC = 12 * 8 - 1; *(u64 *)(GDT_DESC + 2) = (u64)gdt;
  if (mb && *(u32 *)ICC_STOP == 1) {
    __asm__ volatile("mov %0, %%cr3" : : "r"(cr3) : "memory");
    icc_reboot();
  }
  return cr3;
}
