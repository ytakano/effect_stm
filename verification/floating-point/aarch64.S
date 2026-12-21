// The virt machine enters at EL1 with no task switches. Enable FP/SIMD,
// clear traps, FZ and DN, and select round-to-nearest, ties-to-even.
.section .boot,"ax"
.global _start
_start:
    msr daifset, #15
    mrs x0, CurrentEL
    cmp x0, #4
    b.ne failed
    mov x0, #(3 << 20)
    msr cpacr_el1, x0
    isb
    msr fpcr, xzr
    msr fpsr, xzr
    isb
    mrs x0, fpcr
    cbnz x0, failed
    mov x19, #0
    ldr x22, =stack_bottom
    ldr x23, =stack_top
    mov x24, #0x09000000
next_case:
    mov sp, x23
    mov x0, x22
    mov w1, #0xa5
1:  strb w1, [x0], #1
    cmp x0, x23
    b.lo 1b
    mov w0, w19
    ldr x1, =probe_ptr
    ldr x1, [x1]
    blr x1
    mov x20, x0
    mov x1, x22
2:  cmp x1, x23
    b.hs failed
    ldrb w0, [x1], #1
    cmp w0, #0xa5
    b.eq 2b
    sub x21, x23, x1
    add x21, x21, #1

    mov w0, w19
    bl hex
    lsr x0, x20, #32
    bl hex
    mov w0, w20
    bl hex
    mov w0, w21
    bl hex
    mov w0, #10
    strb w0, [x24]
    add w19, w19, #1
    cmp w19, #8
    b.lo next_case
    // The semihosting operation is SYS_EXIT_EXTENDED.
    mov w0, #0x20
    adr x1, done
    hlt #0xf000
failed:
    wfe
    b failed
.balign 8
done: .quad 0x20026, 0
hex:
    mov w1, #8
3:  ror w0, w0, #28
    and w2, w0, #15
    add w3, w2, #48
    add w2, w2, #87
    cmp w3, #57
    csel w2, w3, w2, ls
4:  ldr w3, [x24, #24]
    tbnz w3, #5, 4b
    strb w2, [x24]
    subs w1, w1, #1
    b.ne 3b
    mov w2, #32
    strb w2, [x24]
    ret
