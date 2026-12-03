# Runs an instruction from an unsupported extension (fadd.s): killed by SIGILL.
    .globl _start
_start:
    .word 0x00000053
