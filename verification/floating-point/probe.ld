ENTRY(_start)
SECTIONS {
  . = BASE;
  .boot : { KEEP(*(.boot)) }
  .text : { *(.text .text.*) }
  .probe : ALIGN(8) {
    probe_ptr = .;
    KEEP(*(*11float_probe5PROBE *10long_probe5PROBE))
  }
  ASSERT(SIZEOF(.probe) == 8, "expected one Rust probe pointer")
  .rodata : { *(.rodata .rodata.*) }
  .data : { *(.data .data.*) }
  .bss : { *(.bss .bss.*) }
  stack_bottom = BASE + 0x400000;
  stack_top = stack_bottom + 0x40000;
  ASSERT(. < stack_bottom, "probe overlaps stack")
}
