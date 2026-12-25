bits 32
section .multiboot align=4
    dd 0x1badb002, 0, -0x1badb002

section .text
global _start
extern main
_start:
    cli
    cld
    mov esp, 0x90000
    ; COM1: 8N1 and a 16-byte FIFO for the 11-byte trace.
    mov dx, 0x3fb
    mov al, 3
    out dx, al
    dec dx
    mov al, 7
    out dx, al
    call main
    ; QEMU isa-debug-exit reports (value << 1) | 1.
    add eax, 16
    out 0xf4, eax
    hlt
