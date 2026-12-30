OUTPUT_ARCH(riscv)
ENTRY(_start)
SECTIONS {
    . = 0x80200000;
    .boot : { KEEP(*(.text.boot)) }
    . = ALIGN(4096);
    .vvar (NOLOAD) : { KEEP(*(.test_vvar)) }
    . = ALIGN(4096);
    /* C8-12: helper scans this test-only ELF marker; the preceding pages are the real VvarData. */
    .code_header : { LONG(0x464c457f) }
    .text : { *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    .data : { *(.data .data.*) *(.sdata .sdata.*) }
    . = ALIGN(16);
    PROVIDE(__global_pointer$ = . + 0x800);
    .bss (NOLOAD) : { *(.bss .bss.*) *(.sbss .sbss.*) }
    /DISCARD/ : { *(.eh_frame*) }
}
