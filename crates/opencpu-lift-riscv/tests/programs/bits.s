# Exercises 32-bit ops, shifts, comparisons and sub-word memory accesses;
# prints each result.
    .include "common.inc"
    .globl _start
_start:
    li s0, 0x7fffffff
    addiw a0, s0, 1             # 32-bit overflow, sign-extended
    PRINT_A0
    li s1, -5
    sraiw a0, s1, 1
    PRINT_A0
    li s2, 0x8000000000000001
    srli a0, s2, 63
    PRINT_A0
    srai a0, s2, 62
    PRINT_A0
    li t0, 65
    sll a0, s2, t0              # amount taken mod 64
    PRINT_A0
    li t0, 33
    sllw a0, s0, t0             # amount taken mod 32
    PRINT_A0
    sltu a0, s1, s0             # -5 unsigned is huge
    PRINT_A0
    slt a0, s1, s0
    PRINT_A0
    sltiu a0, zero, 1           # seqz
    PRINT_A0
    xori a0, s1, -1
    PRINT_A0
    subw a0, s1, s0
    PRINT_A0
    # Sub-word stores and loads.
    la s3, scratch
    li t0, 0x1122334455667788
    sd t0, 0(s3)
    li t1, 0xab
    sb t1, 3(s3)
    li t1, -2
    sh t1, 6(s3)
    ld a0, 0(s3)
    PRINT_A0
    lb a0, 3(s3)
    PRINT_A0
    lbu a0, 3(s3)
    PRINT_A0
    lh a0, 6(s3)
    PRINT_A0
    lhu a0, 6(s3)
    PRINT_A0
    lw a0, 4(s3)
    PRINT_A0
    lwu a0, 4(s3)
    PRINT_A0
    auipc a0, 0
    la t0, _start
    sub a0, a0, t0              # offset of the auipc from _start
    PRINT_A0
    EXIT 0

    .data
    .balign 8
scratch:
    .dword 0
