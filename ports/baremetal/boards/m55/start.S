// MPS3 AN547 boots the ELF from ITCM. DTCM holds globals, the high stack
// (0x20030000..0x20040000), the boot stack and QMP's result words.
.syntax unified
.thumb
.section .vectors,"a"
.word 0x20070000, reset
.rept 9
.word fault
.endr
#ifdef PROBES
.word resume_low, fault, fault, request, tick
#else
.rept 5
.word fault
.endr
#endif

.text
.global reset
.thumb_func
reset:
    ldr r0, =0xe000ed88
    ldr r1, =0xf00000
    str r1, [r0]
    dsb
    isb
#ifdef PROBES
    // Eager FP stacking keeps the suspended context intact across PSP switches.
    ldr r0, =0xe000ef34
    ldr r1, [r0]
    bic r1, r1, #(1<<30)
    str r1, [r0]
    ldr r0, =0x20040000
    ldr r1, =0xa55a5aa5
1:  str r1, [r0], #4
    cmp r0, sp
    blo 1b
    cpsie i
#endif
    bl run_trials
    cpsid i
    ldr r4, =0x20078000
    str r0, [r4]
    ldr r1, =0xcafef00d
    str r1, [r4, #4]
1:  wfi
    b 1b

.thumb_func
fault:
    ldr r0, =0x20078000
    ldr r1, [sp,#24]
    str r1, [r0]
    ldr r1, =0xdeadc0de
    str r1, [r0,#4]
2:  b 2b

#ifdef PROBES
.global irq_mask, irq_restore, irq_masked, trigger_irq, dispatch_high
.global ticks_start, ticks_stop, stack_used
.thumb_func
irq_mask:
    mrs r0, primask
    cpsid i
    bx lr
.thumb_func
irq_restore:
    msr primask, r0
    isb
    bx lr
.thumb_func
irq_masked:
    mrs r0, primask
    bx lr

.thumb_func
ticks_start:
    ldr r0, =0xe000e010
    ldr r1, =199
    str r1, [r0,#4]
    str r1, [r0,#8]
    movs r1, #7
    str r1, [r0]
    bx lr
.thumb_func
ticks_stop:
    ldr r0, =0xe000e010
    movs r1, #0
    str r1, [r0]
    dsb
    bx lr
.thumb_func
tick:
    ldr r0, [sp,#24]
    b on_tick

.thumb_func
trigger_irq:
    ldr r0, =0xe000ed04
    mov r1, #(1<<28)
    str r1, [r0]             // PendSV
    dsb
    isb
    bx lr

// Only the single low task can request a dispatch. The ISR records the
// event. Return to thread mode on a fresh PSP frame before touching STM.
.thumb_func
request:
    push {r4,lr}
    bl on_request
    cbnz r0, 1f
    pop {r4,pc}
1:  ldr r0, =0x20040000-32
    ldr r1, =high_thread
    bic r1, r1, #1
    str r1, [r0,#24]
    mov r1, #(1<<24)
    str r1, [r0,#28]
    msr psp, r0
    ldr lr, [sp,#4]
    orr lr, lr, #0x14         // Basic frame, thread mode using PSP
    bx lr
.thumb_func
high_thread:
    bl high_task
    svc #0
    b fault
.thumb_func
resume_low:
    // MSP still holds the interrupted worker's original EXC_RETURN.
    pop {r4,pc}

.thumb_func
dispatch_high:
    push {r4,lr}
    mov r4, sp
    ldr r0, =0x20040000
    mov sp, r0
    bl high_task
    mov sp, r4
    pop {r4,pc}

.thumb_func
stack_used:
    ldr r1, =0x20040000
    ldr r0, =0x20070000
    ldr r2, =0xa55a5aa5
1:  cmp r1, r0
    bhs 2f
    ldr r3, [r1]
    cmp r3, r2
    bne 2f
    adds r1, #4
    b 1b
2:  subs r0, r0, r1
    bx lr
#endif
