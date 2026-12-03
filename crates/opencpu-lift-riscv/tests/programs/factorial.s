# Prints 20! computed by a recursive function (calls, returns, stack frames).
    .include "common.inc"
    .globl _start
_start:
    li a0, 20
    call fact
    PRINT_A0
    EXIT 0

# a0 = a0! (recursive). Multiplication by repeated addition: RV64I has no mul.
fact:
    li t0, 1
    bleu a0, t0, 2f
    addi sp, sp, -16
    sd ra, 8(sp)
    sd a0, 0(sp)
    addi a0, a0, -1
    call fact
    ld t1, 0(sp)        # n
    ld ra, 8(sp)
    addi sp, sp, 16
    # a0 = a0 * t1
    mv t2, a0
    li a0, 0
1:  add a0, a0, t2
    addi t1, t1, -1
    bnez t1, 1b
    ret
2:  li a0, 1
    ret
