ENTRY(_start)
SECTIONS {
    . = 0x40080000;
    .boot : { KEEP(*(.boot)) }
    .text : { *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    .data : { *(.data .data.*) *(.got .got.*) }
    .bss (NOLOAD) : {
        . = ALIGN(16);
        __bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }
    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment*) }
    ASSERT(. <= 0x40400000, "image overlaps reserved stacks")
    /* Three descending 1 MiB stacks. The fixture has no guard pages. */
    __secondary_stack = 0x40500000;
    __high_stack = 0x40600000;
    __boot_stack_bottom = __high_stack;
    __boot_stack = 0x40700000;
    __result = 0x40800000;
}
