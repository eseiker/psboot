/* Protected-mode part of the bzImage.
 * offset 0: 32-bit entry (code32_start; BIOS GRUB linux, our 16-bit setup):
 *   flat segments, paging off, esi = boot_params.
 * offset 0x200: 64-bit entry (kexec_file_load, a loader in long mode):
 *   rsi = boot_params, paging on, identity map. */
	.pushsection .text.head, "ax"
	.code32
	.globl _start
_start:
	cli
	cld
	lea	0x1e8(%esi), %esp	/* boot_params scratch as a 4-byte stack */
	call	1f
1:	pop	%ebp
	sub	$1b, %ebp		/* load address */
	lea	gdt32(%ebp), %eax
	mov	%eax, gdt32_desc+2(%ebp)
	lgdt	gdt32_desc(%ebp)
	/* 0-4 GiB in 2 MiB pages: PML4, PDPT, 4 PDs at boot_pt */
	lea	boot_pt(%ebp), %edi
	xor	%eax, %eax
	mov	$0x1800, %ecx
	rep stosl
	lea	boot_pt+0x1003(%ebp), %eax
	mov	%eax, boot_pt(%ebp)
	lea	boot_pt+0x1000(%ebp), %edi
	lea	boot_pt+0x2003(%ebp), %eax
	mov	$4, %ecx
2:	mov	%eax, (%edi)
	add	$0x1000, %eax
	add	$8, %edi
	loop	2b
	lea	boot_pt+0x2000(%ebp), %edi
	mov	$0x83, %eax
	mov	$2048, %ecx
3:	mov	%eax, (%edi)
	add	$0x200000, %eax
	add	$8, %edi
	loop	3b
	mov	%cr4, %eax
	or	$0x20, %eax		/* PAE */
	mov	%eax, %cr4
	lea	boot_pt(%ebp), %eax
	mov	%eax, %cr3
	mov	$0xc0000080, %ecx	/* EFER.LME */
	rdmsr
	or	$0x100, %eax
	wrmsr
	mov	%cr0, %eax
	or	$0x80000001, %eax
	mov	%eax, %cr0
	lea	from32(%ebp), %eax
	push	$0x08
	push	%eax
	lret

	.code64
from32:
	mov	%esi, %esi
	jmp	entry64

	.balign 8
gdt32:	.quad 0
	.quad 0x00af9a000000ffff	/* 0x08: 64-bit code */
gdt32_desc:
	.word 2 * 8 - 1
	.long 0

	.org 0x200
entry64:
	cli
	cld
	mov	%rsi, %r15
	lea	stack_top(%rip), %rsp
	/* Rust calls memcpy and the like through the GOT, which holds link-time
	 * addresses (shim.ld links at 0): add the load address. */
	lea	_start(%rip), %rax
	lea	got_start(%rip), %rdi
	lea	got_end(%rip), %rcx
2:	cmp	%rcx, %rdi
	jae	3f
	add	%rax, (%rdi)
	add	$8, %rdi
	jmp	2b
3:
	/* The loader's map may cover only RAM (kexec): map everything first,
	 * from a table inside this image, before touching reserved memory. */
	lea	early_pt(%rip), %rdi
	mov	$4, %esi
	mov	%r15, %rdx
	mov	%rdi, %rcx
	call	idmap
	mov	%rax, %cr3
	mov	%r15, %rdi
	call	shim_main		/* returns CR3 */
	mov	%rax, %cr3
	lgdt	{gdt_desc}
	pushq	$0x48
	lea	1f(%rip), %rax
	pushq	%rax
	lretq
1:	mov	$0x18, %eax
	mov	%eax, %ds
	mov	%eax, %es
	mov	%eax, %ss
	mov	%eax, %fs
	mov	%eax, %gs
	mov	${stack}, %rsp
	xor	%ebp, %ebp
	mov	${uboot}, %eax
	jmp	*%rax

	.popsection
	.pushsection .bss, "aw", @nobits
	.balign 4096
early_pt:
	.space 0xa000
boot_pt:
	.space 0x6000
	.balign 16
	.space 0x4000
stack_top:
	.popsection
