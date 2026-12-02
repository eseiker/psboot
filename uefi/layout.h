/* Reserved block that U-Boot keeps using: page tables, GDT, saved e820, stack. */
#define RESV 0x800000
#define RESV_SIZE 0x100000
#define PT_SIZE 0x46000			/* PML5, PML4, 2 PDPTs, 66 PDs */
#define GDT_DESC (RESV + PT_SIZE)	/* descriptor, then the GDT at +0x10 */
#define MAPSAVE (RESV + PT_SIZE + 0x1000)
#define UBOOT 0x900000			/* U-Boot's TEXT_BASE, right after RESV */
#define CMDBUF (MAPSAVE + 0x1000)  /* "bootargs=" + loader cmdline */
#define ONESHOT (CMDBUF + 0x1000)  /* ps5boot.entry= as UTF-16 */
#define NOUART (ONESHOT + 0x1000)  /* a UART in RAM that never has input */
#define ICC_FN (RESV + 0xc0000)    /* uboot.stop=: the PS5 reboot, for U-Boot's go */
