# Prints argv[1..] one per line, then "pagesz=" and AT_PAGESZ from the
# auxiliary vector as 8 little-endian bytes. Exits with argc.
    .globl _start
_start:
    ld s0, 0(sp)            # argc
    addi s1, sp, 8          # argv
    li s2, 1                # i
1:  bge s2, s0, 3f
    slli t0, s2, 3
    add t0, s1, t0
    ld a1, 0(t0)            # argv[i]
    mv a2, zero             # strlen
2:  add t1, a1, a2
    lbu t1, 0(t1)
    beqz t1, 4f
    addi a2, a2, 1
    j 2b
4:  li a0, 1
    li a7, 64               # write
    ecall
    li a0, 1
    la a1, newline
    li a2, 1
    li a7, 64
    ecall
    addi s2, s2, 1
    j 1b
3:  # envp = argv + argc + 1; skip it to reach auxv.
    addi t0, s0, 1
    slli t0, t0, 3
    add t0, s1, t0
5:  ld t1, 0(t0)
    addi t0, t0, 8
    bnez t1, 5b
6:  ld t1, 0(t0)            # auxv key
    ld t2, 8(t0)            # value
    addi t0, t0, 16
    beqz t1, 8f
    li t3, 6                # AT_PAGESZ
    bne t1, t3, 6b
    la a1, pagesz
    sd t2, 7(a1)
    li a0, 1
    li a2, 15
    li a7, 64
    ecall
8:  mv a0, s0
    li a7, 93               # exit
    ecall

    .data
newline: .byte 10
pagesz: .ascii "pagesz="
    .dword 0
