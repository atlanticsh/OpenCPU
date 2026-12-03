# Shared helpers for the test programs. Linux RV64 user-mode ABI:
# a7 = syscall number, a0.. = arguments.

    .equ SYS_WRITE, 64
    .equ SYS_EXIT, 93

# print a0 as 8 little-endian bytes on stdout. Clobbers a0-a2, a7.
    .macro PRINT_A0
    addi sp, sp, -16
    sd a0, 0(sp)
    li a0, 1
    mv a1, sp
    li a2, 8
    li a7, SYS_WRITE
    ecall
    addi sp, sp, 16
    .endm

# exit with status \code.
    .macro EXIT code
    li a0, \code
    li a7, SYS_EXIT
    ecall
    .endm
