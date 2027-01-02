ENTRY(reset)
MEMORY {
    ITCM (rx) : ORIGIN = 0, LENGTH = 512K
    DTCM (rw) : ORIGIN = 0x20000000, LENGTH = 512K
}
SECTIONS {
    .vectors : { KEEP(*(.vectors)) } > ITCM
    .text : { *(.text*) } > ITCM
    .rodata : { *(.rodata*) } > ITCM
    .ARM.exidx : { *(.ARM.exidx*) } > ITCM
    .data : { *(.data*) } > DTCM
    .bss : { *(.bss*) } > DTCM
    ASSERT(. <= 0x20030000, "image overlaps stacks")
}
