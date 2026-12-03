# opencpu-user

User mode for [OpenCPU](https://github.com/atlanticsh/OpenCPU): runs a Linux
RISC-V program as a guest process.

`Process` loads a static RV64 ELF executable, builds the initial stack
(`argv`, `envp`, auxiliary vector) the way Linux does, and runs it block by
block through the lifter and the IR interpreter. System calls are answered
here instead of by a Linux kernel; the outside world (terminal, clock,
randomness) is reached only through the `Host` trait, which the CLI
implements with the real terminal and a browser can implement with a
terminal widget.

- Guest memory: 4 KiB pages mapped on demand; `brk` and anonymous `mmap`.
- System calls: what static C programs need to start, print and exit
  (`write`, `writev`, `read`, `ioctl`, `mmap`, `brk`, `clock_gettime`,
  `uname`, `getrandom`, `exit_group`…). Unknown ones return `-ENOSYS`.
- Faults end the process with the signal Linux would send (`SIGSEGV`,
  `SIGILL`, `SIGBUS`, `SIGTRAP`).

Not yet: dynamically linked programs, files, `fork`/`exec`, threads and
signal handlers.

## Testing

`tests/run.rs` runs real executables and compares their stdout, stderr and
exit status with qemu-riscv64's: a C program linked against musl (stdio,
`malloc`, strings, 64-bit arithmetic), an argument/auxiliary-vector check, an
illegal instruction, and the lifter's end-to-end programs.
