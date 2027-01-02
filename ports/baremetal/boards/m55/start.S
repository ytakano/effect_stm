.syntax unified
.thumb
.section .vectors,"a"
.word 0x20070000, reset
.rept 14
.word fault
.endr

.text
.global reset
.thumb_func
reset:
    ldr r0, =0xe000ed88
    ldr r1, =0xf00000
    str r1, [r0]
    dsb
    isb
    bl run_trials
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
