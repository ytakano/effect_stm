// QEMU virt, EL1h, little-endian AArch64, RAM at 0x40000000.
.section .boot,"ax"
.global _start
_start:
    msr daifset, #0xf
    mrs x0, CurrentEL
    cmp x0, #4
    b.ne .Lfailed
    ldr x0, =__boot_stack
    mov sp, x0
    bl .Lsetup_cpu
    ldr x0, =__bss_start
    ldr x1, =__bss_end
.Lclear:
    cmp x0, x1
    b.hs .Lready
    stp xzr, xzr, [x0], #16
    b .Lclear
.Lready:
    bl run_trials
    b .Lreport
.Lfailed:
    mov w0, #-1
.Lreport:
    ldr x1, =__result
    str w0, [x1]
    dmb sy
    ldr w2, =0xcafef00d
    str w2, [x1, #4]
    dsb sy
.Lpark:
    wfi
    b .Lpark

.Lsetup_cpu:
    mov x0, #(3 << 20)             // Enable FP and SIMD at EL1.
    msr cpacr_el1, x0
    ldr x0, =.Lblocks
    msr ttbr0_el1, x0
    mov x0, #0xff                  // Attr0 WBWA, Attr1 Device-nGnRnE.
    msr mair_el1, x0
    ldr x0, =0x803519              // 39-bit VA, 4 KiB, ISH WBWA, disable TTBR1.
    msr tcr_el1, x0
    dsb sy
    isb
    tlbi vmalle1
    dsb sy
    isb
    mrs x0, sctlr_el1
    orr x0, x0, #1                 // MMU
    orr x0, x0, #4                 // D-cache
    orr x0, x0, #(1 << 12)         // I-cache
    msr sctlr_el1, x0
    isb
    ret

.section .rodata.blocks,"a"
.balign 4096
.Lblocks:
    .quad 0x0060000000000405       // First GiB, device, XN, AF, block.
    .quad 0x0000000040000701       // RAM, normal inner shareable, AF, block.
    .zero 510 * 8
