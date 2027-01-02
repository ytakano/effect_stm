ENTRY(_start)
SECTIONS {
    . = 0x100000;
    .boot : { KEEP(*(.boot)) }
    .text : { *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    .data : { *(.data .data.*) *(.got .got.*) }
    .bss (NOLOAD) : {
        __bss_start = .;
        *(.bss .bss.*)
        . = ALIGN(4);
        __bss_end = .;
    }
    __result = 0x800000;
    ASSERT(__bss_end <= __result, "kernel overlaps QEMU result area")
    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment*) }
}
