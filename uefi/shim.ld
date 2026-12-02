ENTRY(_start)
SECTIONS {
  . = 0;
  .text : { *(.text.head) icc_start = .; *(.text.icc) icc_end = .; *(.text*) }
  .rodata : { *(.rodata*) }
  .data : { *(.data*) }
  _edata = .;
  .bss : { *(.bss*) *(COMMON) }
  _end = .;
  /DISCARD/ : { *(.note*) *(.comment) *(.eh_frame*) }
}
