/* Real-mode setup (SYSLINUX, GRUB linux16, QEMU -kernel): build boot_params
 * with an int 15h e820 map, then enter the 32-bit entry at code32_start.
 * Started from a disk's MBR (psboot-build bios copies bytes 0 to 0x1b7 there,
 * with the shim's first sector in lba), the shim loads itself: disk below. */
	.code16
	.text
	.globl _start
_start:
	/* The MBR: the shim's first 16 sectors to 0x9000:0, then disk. */
	ljmp	$0x07c0, $1f
1:	xor	%ax, %ax
	mov	%ax, %ss
	mov	$0x7c00, %sp
	mov	%cs, %ax
	mov	%ax, %ds
	mov	$dap, %si
	mov	$0x42, %ah
	int	$0x13
	jc	fail
	mov	lba, %eax
	mov	lba + 4, %ebx
	ljmp	$0x9000, $disk
fail:	mov	$msg, %si
2:	lodsb
	test	%al, %al
	jz	3f
	mov	$0x0e, %ah
	xor	%bx, %bx
	int	$0x10
	jmp	2b
3:	hlt
	jmp	3b
msg:	.asciz	"psboot: cannot read the shim\r\n"
	.org	0x1a8
dap:	.byte	16, 0
	.word	16, 0, 0x9000
lba:	.quad	0
	.org 0x1f1
	.byte 5				/* setup_sects */
	.word 0				/* root_flags */
	.long 0				/* syssize (mkbz.py) */
	.word 0, 0, 0			/* ram_size, vid_mode, root_dev */
	.word 0xaa55
	.byte 0xeb, start16 - 1f	/* 0x200 */
1:	.ascii "HdrS"
	.word 0x020f
	.long 0				/* realmode_swtch */
	.word 0, 0			/* start_sys_seg, kernel_version */
	.byte 0				/* type_of_loader */
	.byte 1				/* loadflags: LOADED_HIGH */
	.word 0x8000			/* setup_move_size */
	.long 0x100000			/* code32_start */
	.long 0, 0, 0			/* ramdisk_image, ramdisk_size, bootsect_kludge */
	.word 0				/* heap_end_ptr */
	.byte 0, 0			/* ext_loader_ver, ext_loader_type */
	.long 0				/* cmd_line_ptr */
	.long 0x7fffffff		/* initrd_addr_max */
	.long 0x200000			/* kernel_alignment */
	.byte 1				/* relocatable_kernel */
	.byte 21			/* min_alignment */
	.word 0x23			/* xloadflags: KERNEL_64 | ABOVE_4G | 5LEVEL */
	.long 2047			/* cmdline_size */
	.long 0				/* hardware_subarch */
	.quad 0				/* hardware_subarch_data */
	.long 0, 0			/* payload_offset, payload_length */
	.quad 0				/* setup_data */
	.quad 0x1000000			/* pref_address */
	.long 0				/* init_size (mkbz.py) */
	.long 0, 0			/* handover_offset, kernel_info_offset */

#define BP 0x1000			/* boot_params, relative to the setup segment */
start16:
	cli
	cld
	mov	%ds, %ax
	mov	%ax, %es
	mov	%ax, %ss
	mov	$0x3000, %sp
	sti
	/* boot_params: zero, header from the loader */
	mov	$BP, %di
	xor	%ax, %ax
	mov	$0x800, %cx
	rep stosw
	mov	$0x1f1, %si
	mov	$BP + 0x1f1, %di
	mov	$0x290 - 0x1f1, %cx
	rep movsb
	/* int 15h e820 */
	xor	%ebx, %ebx
	mov	$BP + 0x2d0, %di
2:	mov	$0xe820, %eax
	mov	$0x534d4150, %edx
	mov	$20, %ecx
	int	$0x15
	jc	3f
	cmp	$0x534d4150, %eax
	jne	3f
	incb	BP + 0x1e8
	add	$20, %di
	test	%ebx, %ebx
	jz	3f
	cmpb	$128, BP + 0x1e8
	jb	2b
3:	cli
	in	$0x92, %al		/* fast A20 */
	or	$2, %al
	and	$0xfe, %al
	out	%al, $0x92
	/* patch GDT base and far jump with the segment's physical address */
	xor	%ebx, %ebx
	mov	%ds, %bx
	shl	$4, %ebx
	lea	gdt(%ebx), %eax
	mov	%eax, gdt_desc + 2
	lea	pm32(%ebx), %eax
	mov	%eax, jmpvec
	lgdtl	gdt_desc
	mov	%cr0, %eax
	or	$1, %al
	mov	%eax, %cr0
	.byte 0x66, 0xea		/* ljmpl $0x10, pm32 */
jmpvec:	.long 0
	.word 0x10

	.code32
pm32:
	mov	$0x18, %eax
	mov	%eax, %ds
	mov	%eax, %es
	mov	%eax, %ss
	mov	%eax, %fs
	mov	%eax, %gs
	lea	BP(%ebx), %esi
	jmp	*0x214(%esi)		/* code32_start */

	.balign 8
gdt:	.quad 0, 0
	.quad 0x00cf9a000000ffff	/* 0x10: 32-bit code */
	.quad 0x00cf92000000ffff	/* 0x18: data */
gdt_desc:
	.word 4 * 8 - 1
	.long 0

/* From the MBR, at 0x9000:0 with the boot sector and this setup: ebx:eax =
 * the shim's first LBA, dl = the drive. Reads the 32-bit part through a
 * buffer at 0x10000 to code32_start (int 15h 87h copies above 1 MiB). */
	.code16
#define BUF 0x1000			/* its segment */
disk:
	cli
	mov	%cs, %cx
	mov	%cx, %ds
	mov	%cx, %es
	mov	%cx, %ss
	mov	$0x3000, %sp
	sti
	movzbl	0x1f1, %ecx		/* setup_sects */
	inc	%ecx
	add	%ecx, %eax
	adc	$0, %ebx
	mov	%eax, dlba
	mov	%ebx, dlba + 4
	mov	0x1f4, %ebp		/* syssize: 16-byte units, to sectors */
	add	$31, %ebp
	shr	$5, %ebp
	mov	0x214, %edi		/* code32_start */
1:	mov	$64, %ecx
	cmp	%ecx, %ebp
	jae	2f
	mov	%ebp, %ecx
2:	mov	%cx, dcount
	mov	$ddap, %si
	mov	$0x42, %ah
	int	$0x13
	jc	fail
	mov	%edi, %eax		/* the copy's destination */
	mov	%ax, mgdt + 0x1a
	shr	$16, %eax
	mov	%al, mgdt + 0x1c
	mov	%ah, mgdt + 0x1f
	movzwl	dcount, %ecx
	shl	$8, %cx			/* words */
	mov	$mgdt, %si
	push	%dx
	mov	$0x87, %ah
	int	$0x15
	pop	%dx
	jc	fail
	movzwl	dcount, %eax
	add	%eax, dlba
	adcl	$0, dlba + 4
	sub	%eax, %ebp
	shl	$9, %eax
	add	%eax, %edi
	test	%ebp, %ebp
	jnz	1b
	movb	$0xff, 0x210		/* type_of_loader */
	cmpb	$0, cmdline
	je	start16
	xor	%eax, %eax
	mov	%ds, %ax
	shl	$4, %eax
	add	$cmdline, %eax
	mov	%eax, 0x228		/* cmd_line_ptr */
	jmp	start16

	.balign 4
ddap:	.byte	16, 0
dcount:	.word	0
	.word	0, BUF
dlba:	.quad	0
mgdt:	.quad	0, 0
	.word	0xffff			/* source: BUF */
	.byte	0, 0, BUF >> 12, 0x93, 0, 0
	.word	0xffff			/* destination, set above */
	.byte	0, 0, 0, 0x93, 0, 0
	.quad	0, 0

	.org 5 * 512
/* The kernel command line from the MBR (psboot-build bios), NUL-terminated. */
cmdline:
	.org 6 * 512
