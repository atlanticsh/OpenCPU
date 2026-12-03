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
- A terminal line discipline, like the kernel's: canonical mode with line
  editing (Backspace, Ctrl-U, Ctrl-W, Ctrl-D), echo, raw mode through
  `termios` ioctls, `\n` → `\r\n` output, the window size, and Ctrl-C /
  Ctrl-\ as `SIGINT` / `SIGQUIT`. Hosts only pass raw keystrokes and bytes.
- An in-memory file system: directories, files, symbolic and hard links,
  `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/tty`, loaded from a tar
  archive (ustar, GNU and pax). File descriptors with shared offsets
  (`dup`, `fcntl`), and the file calls: `openat`, `read`/`write` and their
  `p`/`v` variants, `lseek`, `getdents64`, `stat`/`statx`, `mkdirat`,
  `unlinkat`, `renameat2`, `linkat`, `symlinkat`, `readlinkat`, `chdir`,
  `getcwd`, `fchmodat`, `utimensat`, `ftruncate`, file-backed `mmap`…
- Processes: `fork`/`vfork` (`clone`), `execve` (static ELFs and `#!`
  scripts), `exit`, `wait4`, `kill`, process groups and sessions, with the
  terminal's foreground group getting Ctrl-C. A round-robin scheduler runs
  them in turn, each with its own memory, registers, descriptors and
  working directory.
- Pipes (`pipe2`) shared across processes, with blocking, `EOF` when the
  last writer closes and `SIGPIPE`/`EPIPE` without readers; `ppoll` on
  pipes, files and the terminal.
- Signals: `rt_sigaction`, masks (`rt_sigprocmask`, `rt_sigsuspend`),
  handlers on a Linux-layout frame (`siginfo_t`, `ucontext_t`) returning
  through `rt_sigreturn`, `SA_RESTART`/`EINTR`, `SIGCHLD`; `nanosleep`.
- Nothing blocks the host: a call that must wait (keyboard, pipe, child,
  timer) is retried later. When every process waits, `step` returns
  `StepStatus::Blocked` and the host waits for input or until
  `Process::timer_deadline` (how the browser waits for the keyboard).
- Static and static-pie executables (PIEs are loaded at a fixed base).
- Faults end the process with the signal Linux would send (`SIGSEGV`,
  `SIGILL`, `SIGBUS`, `SIGTRAP`).

Not yet: dynamically linked programs, threads, job control stops
(`SIGTSTP`), handlers for faults (`SIGSEGV` always kills); no permission
checks (one user owns every file).

## Testing

`tests/run.rs` runs real executables and compares their stdout, stderr and
exit status with qemu-riscv64's: a C program linked against musl (stdio,
`malloc`, strings, 64-bit arithmetic), an argument/auxiliary-vector check, an
illegal instruction, and the lifter's end-to-end programs. An interactive C
program (`interact.c`) is driven with scripted keystrokes to check line
editing, raw mode, Ctrl-C and waiting for input. `fstest.c` exercises the
file system (create, append, seek, `pread`, `dup`, links, rename, unlink of
an open file, directories, errors, `/dev` files…); its output must match a
real Linux kernel's, recorded under qemu-riscv64 in an empty directory.
`proctest.c` does the same for processes, pipes and signals.

`tests/busybox.rs` runs BusyBox applets (`cat`, `wc`, `grep`, `sed`, `ls
-R`, `stat`, `md5sum`, `sha256sum`…) and `busybox sh` scripts (pipelines,
`#!` scripts, `$(…)`, `trap`, `kill`) against outputs recorded from qemu,
and drives an interactive `sh` where Ctrl-C kills a `sleep` but not the
shell.
BusyBox is GPL-licensed and not committed: `tests/busybox/fetch.sh DIR`
downloads Alpine's static build, and `OPENCPU_BUSYBOX=DIR/busybox` enables
the test.
