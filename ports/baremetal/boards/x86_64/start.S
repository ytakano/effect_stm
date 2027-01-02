// QEMU pc, qemu64. Multiboot v1 address fields describe the raw -kernel image.
.set STACK_BYTES, 256 * 1024
.set STACK_PAINT, 0xa55a5aa5

.section .boot,"ax"
.code32
.balign 4
header:
    .long 0x1badb002, 0x10000, -(0x1badb002 + 0x10000)
    .long header, header, 0, 0, _start

.global _start
_start:
    cli
    cld
    mov $__bss_start, %edi
    mov $__bss_end, %ecx
    sub %edi, %ecx
    shr $2, %ecx
    xor %eax, %eax
    rep stosl

    // Identity map the image, stacks and result area using 2 MiB pages.
    movl $(pdpt + 3), pml4
    movl $(ram_pd + 3), pdpt
    mov $ram_pd, %edi
    mov $0x83, %eax
    mov $8, %ecx
1:
    stosl
    add $4, %edi
    add $0x200000, %eax
    loop 1b
#ifdef PROBES
    // The PC's xAPIC MMIO page lies in PDPT[3], PDE[503]. Map it uncached.
    movl $(io_pd + 3), pdpt + 3*8
    movl $0xfee0009b, io_pd + 503*8
    // Paint all three adjacent stacks before using any of them.
    mov $low_base, %edi
    mov $(3 * STACK_BYTES / 4), %ecx
    mov $STACK_PAINT, %eax
    rep stosl
    xor %esi, %esi              // BSP
#endif

enable_long_mode:
    mov %cr4, %eax
    or $0x220, %eax             // PAE and OSFXSR for interrupt state saves
    mov %eax, %cr4
    mov $pml4, %eax
    mov %eax, %cr3
    mov $0xc0000080, %ecx      // EFER.LME
    rdmsr
    or $0x100, %eax
    wrmsr
    lgdt gdtr
    mov %cr0, %eax
    or $0x80000000, %eax
    mov %eax, %cr0
    ljmp $8, $long_mode

.balign 8
gdt:
    .quad 0, 0xaf9a000000ffff, 0xcf92000000ffff
#ifdef PROBES
    .quad 0xcf9a000000ffff       // 32-bit code for the AP
#endif
gdtr:
    .word gdtr - gdt - 1
    .long gdt

.code64
long_mode:
    mov $16, %eax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
#ifdef PROBES
    test %esi, %esi
    jnz secondary
#endif
    mov $low_top, %rsp
#ifdef PROBES
    call init_interrupts
    sti
#endif
    call run_trials
    cli
    mov %eax, __result
    movl $0xcafef00d, __result+4
halt:
    hlt
    jmp halt

.bss
.balign 4096
pml4:   .skip 4096
pdpt:   .skip 4096
ram_pd: .skip 4096
#ifdef PROBES
io_pd:  .skip 4096
idt:    .skip 4096
#endif
low_base:
    .skip STACK_BYTES
low_top:
#ifdef PROBES
    .skip STACK_BYTES
high_top:
    .skip STACK_BYTES
secondary_top:

.section .rodata
idtr:
    .word 4095
    .quad idt

.text
.set LAPIC, 0xfee00000
.set TICK,  0x20
.set WAKE,  0x30
.set AP_BASE, 0x8000

// BSP low-stack watermark, in bytes, including interrupt frames. This is a
// lower bound on peak stack demand. Skipped slots, writes matching the paint
// and interrupts during the scan can hide stack use.
.global stack_used
stack_used:
    mov $low_base, %edi
    mov $(STACK_BYTES / 4), %ecx
    mov $STACK_PAINT, %eax
    repe scasl
    jne 1f
    xor %eax, %eax
    ret
1:
    lea 4(,%rcx,4), %eax
    ret

// The probe machine has exactly two CPUs with xAPIC IDs 0 and 1. QEMU
// accepts INIT followed by one SIPI without a physical reset delay.
.global start_secondary
start_secondary:
    mov $ap_boot, %esi
    mov $AP_BASE, %edi
    mov $(ap_end - ap_boot), %ecx
    rep movsb
    mfence
    mov $LAPIC, %edx
    movl $0x01000000, 0x310(%rdx)
    movl $0x4500, 0x300(%rdx)
    movl $0x01000000, 0x310(%rdx)
    movl $(0x4600 + (AP_BASE >> 12)), 0x300(%rdx)
    xor %eax, %eax
    ret

.code16
ap_boot:
    cli
    cld
    xor %ax, %ax
    mov %ax, %ds
    lgdtl AP_BASE + ap_gdtr - ap_boot
    mov %cr0, %eax
    and $0x9fffffff, %eax       // Enable caching (clear CD and NW).
    or $1, %eax                 // Enter protected mode.
    mov %eax, %cr0
    ljmpl $24, $ap32
ap_gdtr:
    .word gdtr - gdt - 1
    .long gdt
ap_end:

.code32
ap32:
    mov $16, %eax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    mov $1, %esi
    jmp enable_long_mode

.code64
secondary:
    // Only the BSP receives interrupts. The second worker runs NoControl.
    mov $secondary_top, %rsp
    call secondary_main
    jmp halt

// All entry points are in the low 4 GiB. The upper halves of the interrupt
// gates (IST=0, DPL=0) are already zeroed at boot.
.macro gate vector handler
    mov $\handler, %eax
    mov %ax, idt + \vector*16
    movl $0x8e000008, idt + \vector*16 + 2
    shr $16, %eax
    mov %ax, idt + \vector*16 + 6
.endm

init_interrupts:
    gate TICK timer_irq
    gate WAKE wake_irq
    gate 0x27 spurious
    gate 0xff spurious
    lidt idtr
    mov $LAPIC, %edx
    movl $0x1ff, 0xf0(%rdx)    // Enable local APIC, spurious vector 255.

    // Remap the cascaded 8259s to vectors 32..47. Leave all lines masked
    // until ticks_start enables PIT channel 0 for PC sampling on the BSP.
    mov $0x11, %al
    out %al, $0x20
    out %al, $0xa0
    mov $TICK, %al
    out %al, $0x21
    mov $(TICK + 8), %al
    out %al, $0xa1
    mov $4, %al
    out %al, $0x21
    mov $2, %al
    out %al, $0xa1
    mov $1, %al
    out %al, $0x21
    out %al, $0xa1
    mov $0xff, %al
    out %al, $0xa1
    jmp ticks_stop

.global ticks_start, ticks_stop
ticks_start:
    mov $0x34, %al              // Low/high bytes, periodic rate generator.
    out %al, $0x43
    mov $119, %al               // 1,193,182 Hz / 119 = approximately 10 kHz.
    out %al, $0x40
    xor %eax, %eax
    out %al, $0x40
    mov $0xfe, %al
    out %al, $0x21
    ret
ticks_stop:
    mov $0xff, %al
    out %al, $0x21
    ret

.global irq_mask, irq_masked, irq_restore
irq_mask:
    pushfq
    cli
    jmp read_if
irq_masked:
    pushfq
read_if:
    pop %rax
    shr $9, %eax
    not %eax
    and $1, %eax
    ret
irq_restore:
    test %edi, %edi
    jnz 1f
    sti
1:
    ret

// The self-IPI uses normal maskable interrupt delivery, including IF=0.
.global trigger_irq
trigger_irq:
    mov $LAPIC, %edx
    movl $(0x40000 + WAKE), 0x300(%rdx)
    ret

// Long mode aligns RSP before pushing the five-word return frame. These
// nine volatile registers restore alignment for FXSAVE and SysV calls.
// x86_64-unknown-none has no red zone and uses no AVX state.
.macro save_context
    cld
    push %rax
    push %rcx
    push %rdx
    push %rsi
    push %rdi
    push %r8
    push %r9
    push %r10
    push %r11
    sub $512, %rsp
    fxsave64 (%rsp)
.endm

timer_irq:
    save_context
    mov 512+9*8(%rsp), %rdi
    call on_tick
    mov $0x20, %al
    out %al, $0x20              // Master PIC EOI.
    jmp resume

wake_irq:
    save_context
    call on_request
    mov $LAPIC, %edx
    movl $0, 0xb0(%rdx)         // Local APIC EOI.
    test %eax, %eax
    jz resume

    // Leave the full low-task context on its own stack. Return from the IRQ
    // into the high task with IF set. Its only input is the saved low RSP.
    mov %rsp, %r11
    pushq $16
    pushq $high_top
    pushq $0x202
    pushq $8
    pushq $high_entry
    iretq

high_entry:
    sub $16, %rsp
    mov %r11, (%rsp)
    call high_task
    cli
    mov (%rsp), %rsp
resume:
    fxrstor64 (%rsp)
    add $512, %rsp
    pop %r11
    pop %r10
    pop %r9
    pop %r8
    pop %rdi
    pop %rsi
    pop %rdx
    pop %rcx
    pop %rax
spurious:
    iretq

// The deferred path starts in the low task, outside an interrupt frame.
// The dispatcher admits at most one activation on the high stack.
.global dispatch_high
dispatch_high:
    mov %rsp, %r11
    mov $high_top, %rsp
    sub $16, %rsp
    mov %r11, (%rsp)
    call high_task
    mov (%rsp), %rsp
    ret
#endif
