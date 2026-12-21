// QEMU Multiboot enters in 32-bit protected mode. Keep floating point
// disabled to exercise the default x86_64-unknown-none software ABI.
.section .boot,"ax"
.code32
.balign 4
.long 0x1badb002, 0, -0x1badb002
.global _start
_start:
    cli
    cld
    mov $pml4, %edi
    mov $3072, %ecx
    xor %eax, %eax
    rep stosl
    movl $(pdpt + 3), pml4
    movl $(pd + 3), pdpt
    mov $pd, %edi
    mov $0x83, %eax
    mov $512, %ecx
1:  mov %eax, (%edi)
    add $0x200000, %eax
    add $8, %edi
    loop 1b
    mov %cr4, %eax
    or $0x20, %eax
    mov %eax, %cr4
    mov $pml4, %eax
    mov %eax, %cr3
    mov $0xc0000080, %ecx
    rdmsr
    or $0x100, %eax
    wrmsr
    lgdt gdt_ptr
    mov %cr0, %eax
    or $0x80000005, %eax
    mov %eax, %cr0
    ljmp $8, $long_mode
.balign 8
gdt:
    .quad 0, 0x00af9a000000ffff, 0x00cf92000000ffff
gdt_ptr:
    .word 23
    .long gdt

.code64
long_mode:
    mov $16, %eax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    xor %r12d, %r12d
next_case:
    mov $stack_top, %esp
    mov $stack_bottom, %edi
    mov %esp, %ecx
    sub %edi, %ecx
    mov $0xa5, %al
    rep stosb
    mov %r12d, %edi
    call *probe_ptr(%rip)
    mov %rax, %r13
    mov $stack_bottom, %edi
    mov %esp, %ecx
    sub %edi, %ecx
    mov $0xa5, %al
    repe scasb
    lea 1(%rcx), %r14d

    mov %r12d, %eax
    call hex
    mov %r13, %rax
    shr $32, %rax
    call hex
    mov %r13d, %eax
    call hex
    mov %r14d, %eax
    call hex
    mov $10, %al
    out %al, $0xe9
    inc %r12d
    cmp $8, %r12d
    jb next_case
    mov $16, %eax
    out %eax, $0xf4
    hlt
hex:
    mov %eax, %edx
    mov $8, %ecx
2:  rol $4, %edx
    mov %dl, %al
    and $15, %al
    add $48, %al
    cmp $57, %al
    jbe 3f
    add $39, %al
3:  out %al, $0xe9
    loop 2b
    mov $32, %al
    out %al, $0xe9
    ret

.bss
.balign 4096
pml4: .skip 4096
pdpt: .skip 4096
pd:   .skip 4096
