# Bubble-sorts 16 signed 64-bit values in memory, then prints them, their
# sum, and whether they are sorted. Exits with status 7.
    .include "common.inc"
    .globl _start
_start:
    la s0, values
    li s1, 16                   # n
    # Bubble sort: for i in n-1..1, for j in 0..i, swap if v[j] > v[j+1].
    addi s2, s1, -1
outer:
    beqz s2, sorted
    li s3, 0
    mv s4, s0
inner:
    ld t0, 0(s4)
    ld t1, 8(s4)
    ble t0, t1, 1f
    sd t1, 0(s4)
    sd t0, 8(s4)
1:  addi s4, s4, 8
    addi s3, s3, 1
    blt s3, s2, inner
    addi s2, s2, -1
    j outer
sorted:
    # Print every value and accumulate the sum.
    li s5, 0
    mv s4, s0
    mv s3, s1
2:  ld a0, 0(s4)
    add s5, s5, a0
    PRINT_A0
    addi s4, s4, 8
    addi s3, s3, -1
    bnez s3, 2b
    mv a0, s5
    PRINT_A0
    EXIT 7

    .data
    .balign 8
values:
    .dword 42, -7, 1000000000000, 0, -9223372036854775808, 9223372036854775807
    .dword 3, 3, -1, 17, 255, -256, 65536, -65537, 12345678901, 8
