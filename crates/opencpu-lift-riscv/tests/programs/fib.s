# Prints fib(90), computed iteratively.
    .include "common.inc"
    .globl _start
_start:
    li t0, 0            # fib(i)
    li t1, 1            # fib(i+1)
    li t2, 90           # iterations left
1:  add t3, t0, t1
    mv t0, t1
    mv t1, t3
    addi t2, t2, -1
    bnez t2, 1b
    mv a0, t0
    PRINT_A0
    EXIT 0
