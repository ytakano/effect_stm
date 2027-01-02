// QEMU pc, qemu64. Multiboot v1 address fields describe the raw -kernel image.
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

    mov %cr4, %eax
    or $0x20, %eax              // PAE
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
gdtr:
    .word gdtr - gdt - 1
    .long gdt

.code64
long_mode:
    mov $16, %eax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    mov $low_top, %rsp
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
    .skip 256 * 1024
low_top:
