ENTRY(_start)
SECTIONS {
  . = 0;
  .text : { *(.text.head) icc_start = .; *(.text.icc) icc_end = .; *(.text*) }
  .rodata : { *(.rodata*) }
  .got : { got_start = .; *(.got) got_end = .; *(.got.plt) }
  .data : { *(.data*) }
  _edata = .;
  .bss : { *(.bss*) *(COMMON) }
  _end = .;
  /DISCARD/ : { *(.note*) *(.comment) *(.eh_frame*) *(.debug*) }
}
