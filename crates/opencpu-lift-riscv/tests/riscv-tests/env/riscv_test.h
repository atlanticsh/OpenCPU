// OpenCPU test environment for the official riscv-tests ISA suites.
//
// Replaces riscv-test-env's machine-mode "p" environment with a Linux
// user-mode one: tests start at _start, run in user mode, and report through
// the exit system call. Status 0 means pass; any other status is the number of
// the failing test case (TESTNUM).

#ifndef _ENV_OPENCPU_USER_H
#define _ENV_OPENCPU_USER_H

#define TESTNUM gp

#define RVTEST_RV64U .macro init; .endm
#define RVTEST_RV32U .macro init; .endm

// Floating-point tests start with fcsr cleared (user mode needs no
// mstatus.FS setup).
#define RVTEST_RV64UF .macro init; csrwi fcsr, 0; .endm
#define RVTEST_RV32UF .macro init; csrwi fcsr, 0; .endm

#define RVTEST_CODE_BEGIN \
        .text; \
        .align 6; \
        .globl _start; \
_start: \
        init;

#define RVTEST_CODE_END unimp

#define RVTEST_PASS \
        fence; \
        li a0, 0; \
        li a7, 93; \
        ecall

#define RVTEST_FAIL \
        fence; \
        mv a0, TESTNUM; \
        li a7, 93; \
        ecall

#define EXTRA_DATA

#define RVTEST_DATA_BEGIN \
        EXTRA_DATA \
        .align 4; \
        .global begin_signature; \
begin_signature:

#define RVTEST_DATA_END \
        .align 4; \
        .global end_signature; \
end_signature:

#endif
