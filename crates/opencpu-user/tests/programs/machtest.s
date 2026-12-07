# Ends in the ways a machine reports, for tests/machine.rs. argv[1][0]
# picks one:
#   c  spins forever: RLIMIT_CPU ends it (SIGXCPU, then SIGKILL).
#   f  writes a byte to "f" in its working directory: under RLIMIT_FSIZE 0,
#      SIGXFSZ ends it.
#   m  maps 1 GiB and writes to it without checking: under RLIMIT_AS the
#      mmap is refused and its error used as an address (SIGSEGV), as a
#      careless program would.
#   o  forks; the parent exits at once, and the child waits until it has
#      been adopted, then writes its new parent's pid as one digit to
#      standard output (inherited from the parent) and exits.
#   w  writes 128 KiB to standard output in 4 KiB writes, then exits
#      (status 2 if a write fails): twice what a pipe holds.
#   b  forks; the parent exits, and the child waits forever in ppoll (a
#      program left running in the background).
#   s  on a terminal: blocks SIGWINCH, writes the window size (struct
#      winsize, 8 bytes), reads a byte, writes the size again and the
#      pending signals (8 bytes), and exits.
#   i  watches its working directory with inotify (IN_CREATE, IN_MODIFY,
#      IN_CLOSE_WRITE), waits for events, writes what one read returned
#      (struct inotify_event records) and exits.
#   r  writes the first 4 KiB of the file argv[2] and exits.
#   z  a zygote: makes a pipe (descriptors 3 and 4, keeping both ends) and
#      reads up to 4 KiB from 3, which waits forever unless the host
#      forks it with a request there; writes what the read returned and
#      exits.
# Without an argument it exits with status 1.
    .globl _start
_start:
    ld t0, 0(sp)            # argc
    li t1, 2
    blt t0, t1, usage
    ld t0, 16(sp)           # argv[1]
    lbu t0, 0(t0)
    li t1, 'c'
    beq t0, t1, spin
    li t1, 'f'
    beq t0, t1, file
    li t1, 'm'
    beq t0, t1, memory
    li t1, 'o'
    beq t0, t1, orphan
    li t1, 'w'
    beq t0, t1, writer
    li t1, 'b'
    beq t0, t1, background
    li t1, 's'
    beq t0, t1, size
    li t1, 'i'
    beq t0, t1, watch
    li t1, 'r'
    beq t0, t1, readfile
    li t1, 'z'
    beq t0, t1, zygote
usage:
    li a0, 1
    li a7, 93               # exit
    ecall

spin:
    j spin

file:
    li a0, -100             # AT_FDCWD
    la a1, name
    li a2, 0x241            # O_WRONLY | O_CREAT | O_TRUNC
    li a3, 0644
    li a7, 56               # openat
    ecall
    la a1, name
    li a2, 1
    li a7, 64               # write(fd, "f", 1)
    ecall
    li a0, 0
    li a7, 93
    ecall

memory:
    li a0, 0
    li a1, 1
    slli a1, a1, 30         # 1 GiB
    li a2, 3                # PROT_READ | PROT_WRITE
    li a3, 0x22             # MAP_PRIVATE | MAP_ANONYMOUS
    li a4, -1
    li a5, 0
    li a7, 222              # mmap
    ecall
    sd zero, 0(a0)
    li a0, 0
    li a7, 93
    ecall

orphan:
    li a7, 172              # getpid
    ecall
    mv s0, a0
    li a0, 17               # SIGCHLD: fork
    li a1, 0
    li a2, 0
    li a3, 0
    li a4, 0
    li a7, 220              # clone
    ecall
    bnez a0, parent
1:  li a7, 173              # getppid
    ecall
    bne a0, s0, 2f
    li a7, 124              # sched_yield
    ecall
    j 1b
2:  addi a0, a0, '0'
    addi sp, sp, -16
    sb a0, 0(sp)
    li a0, 1
    mv a1, sp
    li a2, 1
    li a7, 64               # write
    ecall
    li a0, 0
    li a7, 93
    ecall
parent:
    li a0, 0
    li a7, 94               # exit_group
    ecall

writer:
    li t1, 4096
    sub sp, sp, t1
    li s0, 32
1:  li a0, 1
    mv a1, sp
    li a2, 4096
    li a7, 64               # write
    ecall
    bltz a0, 2f
    addi s0, s0, -1
    bnez s0, 1b
    li a0, 0
    li a7, 93
    ecall
2:  li a0, 2
    li a7, 93
    ecall

background:
    li a0, 17               # SIGCHLD: fork
    li a1, 0
    li a2, 0
    li a3, 0
    li a4, 0
    li a7, 220              # clone
    ecall
    bnez a0, parent
1:  li a0, 0
    li a1, 0
    li a2, 0
    li a3, 0
    li a4, 8
    li a7, 73               # ppoll(NULL, 0, NULL, NULL): waits forever
    ecall
    j 1b

size:
    addi sp, sp, -32
    li t0, 1
    slli t0, t0, 27         # SIGWINCH (28)
    sd t0, 0(sp)
    li a0, 0                # SIG_BLOCK
    mv a1, sp
    li a2, 0
    li a3, 8
    li a7, 135              # rt_sigprocmask
    ecall
    call winsize
    li a0, 0
    addi a1, sp, 16
    li a2, 1
    li a7, 63               # read
    ecall
    call winsize
    addi a0, sp, 8
    li a1, 8
    li a7, 136              # rt_sigpending
    ecall
    li a0, 1
    addi a1, sp, 8
    li a2, 8
    li a7, 64
    ecall
    li a0, 0
    li a7, 93
    ecall

# Writes struct winsize of standard input to standard output.
winsize:
    addi sp, sp, -16
    li a0, 0
    li a1, 0x5413           # TIOCGWINSZ
    mv a2, sp
    li a7, 29               # ioctl
    ecall
    li a0, 1
    mv a1, sp
    li a2, 8
    li a7, 64
    ecall
    addi sp, sp, 16
    ret

    .section .rodata
name:
    .asciz "f"

    .text
watch:
    li a0, 0
    li a7, 26               # inotify_init1
    ecall
    mv s0, a0
    la a1, dot
    li a2, 0x10a            # IN_CREATE | IN_MODIFY | IN_CLOSE_WRITE
    li a7, 27               # inotify_add_watch
    ecall
    li t1, 4096
    sub sp, sp, t1
    mv a0, s0
    mv a1, sp
    li a2, 4096
    li a7, 63               # read
    ecall
    j output

readfile:
    ld a1, 24(sp)           # argv[2]
    li a0, -100             # AT_FDCWD
    li a2, 0                # O_RDONLY
    li a7, 56               # openat
    ecall
    bltz a0, usage
    li t1, 4096
    sub sp, sp, t1
    mv a1, sp
    li a2, 4096
    li a7, 63               # read
    ecall
output:
    mv a2, a0               # what the read returned
    bltz a2, usage
    li a0, 1
    mv a1, sp
    li a7, 64               # write
    ecall
    li a0, 0
    li a7, 93
    ecall

zygote:
    addi sp, sp, -16
    mv a0, sp
    li a1, 0
    li a7, 59               # pipe2(fds, 0)
    ecall
    bnez a0, usage
    lw a0, 0(sp)            # the read end
    li t1, 4096
    sub sp, sp, t1
    mv a1, sp
    li a2, 4096
    li a7, 63               # read
    ecall
    j output

    .section .rodata
dot:
    .asciz "."
