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
#ifdef PROBES
    // No stack access precedes this fill.
    ldr x0, =__boot_stack_bottom
    ldr x1, =0xa55a5aa5a55a5aa5
1:  stp x1, x1, [x0], #16
    cmp sp, x0
    b.hi 1b

    bl .Lsetup_irq
#endif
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
    .ltorg

#ifdef PROBES
.global start_secondary
start_secondary:
    // Publish the initialized image before PSCI CPU_ON via QEMU's HVC
    // conduit. Only the boot CPU configures and receives interrupts.
    dsb sy
    ldr x0, =0xc4000003
    mov x1, #1
    adr x2, .Lsecondary
    mov x3, #0
    hvc #0
    ret

.Lsecondary:
    msr daifset, #0xf
    ldr x0, =__secondary_stack
    mov sp, x0
    bl .Lsetup_cpu
    bl secondary_main
    b .Lpark

// Sample after stopping the timer, from the low task. Count changed
// words from the deepest write to the top, including IRQ frames. Holes
// below the last write and values matching the paint can hide usage.
// The high and secondary stacks are separate and are not measured.
.global stack_used
stack_used:
    ldr x0, =__boot_stack_bottom
    ldr x1, =__boot_stack
    ldr w2, =0xa55a5aa5
1:  ldr w3, [x0]
    cmp w3, w2
    b.ne 2f
    add x0, x0, #4
    cmp x0, x1
    b.lo 1b
2:  sub x0, x1, x0
    ret

.equ GICD, 0x08000000
.equ GICC, 0x08010000
.equ TIMER, 27                     // Virtual timer PPI.
.equ PERIOD, 3125                  // 50 us at QEMU virt's 62.5 MHz.

.Lsetup_irq:
    adr x0, .Lvectors
    msr vbar_el1, x0
    msr cntv_ctl_el0, xzr
    isb
    mov x0, #GICD
    mov w1, #0x80
    strb w1, [x0, #0x400]          // SGI 0 and timer interrupt priorities.
    strb w1, [x0, #(0x400 + TIMER)]
    mov w1, #(1 << TIMER)
    str w1, [x0, #0x100]           // ISENABLER0 (SGIs always enabled).
    mov w1, #1
    str w1, [x0]                   // Distributor CTLR.
    mov x0, #GICC
    mov w2, #0xff
    str w2, [x0, #4]               // PMR
    str w1, [x0]                   // CPU interface CTLR.
    dsb sy
    msr daifclr, #2
    isb
    ret

.global irq_mask, irq_restore, irq_masked
irq_mask:
    mrs x0, daif
    msr daifset, #2
    isb
    ubfx w0, w0, #7, #1
    ret
irq_restore:
    cbnz w0, 1f
    msr daifclr, #2
    isb
    ret
1:  msr daifset, #2
    isb
    ret
irq_masked:
    mrs x0, daif
    ubfx w0, w0, #7, #1
    ret

.global trigger_irq
trigger_irq:
    mov x0, #GICD
    mov w1, #(2 << 24)             // SGIR TargetListFilter = self, SGI 0.
    dsb ishst
    str w1, [x0, #0xf00]
    dsb sy
    isb
    ret

.global ticks_start, ticks_stop
ticks_start:
    mov w0, #PERIOD
    msr cntv_tval_el0, x0
    mov w0, #1
    msr cntv_ctl_el0, x0
    isb
    ret
ticks_stop:
    msr cntv_ctl_el0, xzr
    isb
    ret

// Deferred delivery from the low task. High always runs to completion.
.global dispatch_high
dispatch_high:
    stp x19, x30, [sp, #-16]!
    mov x19, sp
    ldr x0, =__high_stack
    mov sp, x0
    bl high_task
    mov sp, x19
    ldp x19, x30, [sp], #16
    ret
    .ltorg

.balign 2048
.Lvectors:
    .rept 5
        b .Lfailed
        .balign 128
    .endr
    b .Lirq                        // Current EL with SP_EL1, IRQ.
    .balign 128
    .rept 10
        b .Lfailed
        .balign 128
    .endr

// An IRQ can interrupt arbitrary Rust instructions, including NEON code.
// Keep the entire interrupted context on the interrupted task's stack.
.macro context op
    \op x0, x1, [sp, #0]
    \op x2, x3, [sp, #16]
    \op x4, x5, [sp, #32]
    \op x6, x7, [sp, #48]
    \op x8, x9, [sp, #64]
    \op x10, x11, [sp, #80]
    \op x12, x13, [sp, #96]
    \op x14, x15, [sp, #112]
    \op x16, x17, [sp, #128]
    \op x18, x19, [sp, #144]
    \op x20, x21, [sp, #160]
    \op x22, x23, [sp, #176]
    \op x24, x25, [sp, #192]
    \op x26, x27, [sp, #208]
    \op x28, x29, [sp, #224]
    \op q0, q1, [sp, #288]
    \op q2, q3, [sp, #320]
    \op q4, q5, [sp, #352]
    \op q6, q7, [sp, #384]
    \op q8, q9, [sp, #416]
    \op q10, q11, [sp, #448]
    \op q12, q13, [sp, #480]
    \op q14, q15, [sp, #512]
    \op q16, q17, [sp, #544]
    \op q18, q19, [sp, #576]
    \op q20, q21, [sp, #608]
    \op q22, q23, [sp, #640]
    \op q24, q25, [sp, #672]
    \op q26, q27, [sp, #704]
    \op q28, q29, [sp, #736]
    \op q30, q31, [sp, #768]
.endm

.Lirq:
    sub sp, sp, #800
    context stp
    mrs x0, elr_el1
    mrs x1, spsr_el1
    mrs x2, fpcr
    mrs x3, fpsr
    stp x30, x0, [sp, #240]
    stp x1, x2, [sp, #256]
    str x3, [sp, #272]
    mov x20, #GICC
    mov w21, wzr
    ldr w19, [x20, #0x0c]          // IAR
    and w1, w19, #1023
    cmp w1, #1023                  // Spurious, no EOI.
    b.eq .Lresume
    cbz w1, .Lrequest
    cmp w1, #TIMER
    b.ne .Lfailed
    mrs x1, cntv_ctl_el0
    tbz x1, #0, .Leoi              // Already stopped by the interrupted task.
    msr cntv_ctl_el0, xzr
    isb
    bl on_tick                     // x0 still contains the interrupted PC.
    bl ticks_start
    b .Leoi
.Lrequest:
    bl on_request
    mov w21, w0
.Leoi:
    dsb sy
    str w19, [x20, #0x10]          // EOIR, including the SGI source CPU.
    cbz w21, .Lresume

    // Return from the IRQ to a fresh high task. Its callee-saved x19
    // points at the suspended low frame, which includes the original PC.
    dsb sy
    mov x19, sp
    ldr x0, =__high_stack
    mov sp, x0
    adr x0, .Lhigh
    msr elr_el1, x0
    eret
.Lhigh:
    bl high_task
    msr daifset, #2
    isb
    mov sp, x19
.Lresume:
    ldp x30, x0, [sp, #240]
    ldp x1, x2, [sp, #256]
    ldr x3, [sp, #272]
    msr elr_el1, x0
    msr spsr_el1, x1
    msr fpcr, x2
    msr fpsr, x3
    context ldp
    add sp, sp, #800
    eret
#endif

.section .rodata.blocks,"a"
.balign 4096
.Lblocks:
    .quad 0x0060000000000405       // First GiB, device, XN, AF, block.
    .quad 0x0000000040000701       // RAM, normal inner shareable, AF, block.
    .zero 510 * 8
