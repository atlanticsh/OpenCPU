# opencpu-user

User mode for [OpenCPU](https://github.com/atlanticsh/OpenCPU): runs a Linux
RISC-V program as a guest process.

`Process` loads an RV64 ELF executable (static, or dynamically linked with its loader), builds the initial stack
(`argv`, `envp`, auxiliary vector) the way Linux does, and runs it block by
block through the lifter, the optimizer and the IR interpreter; with a
`JitEngine` (`Process::set_jit`), hot blocks are compiled to WebAssembly.
System calls are answered
here instead of by a Linux kernel; the outside world (terminal, clock,
randomness) is reached only through the `Host` trait, which the CLI
implements with the real terminal and a browser can implement with a
terminal widget.

- Execution: blocks are lifted, optimized (`opencpu-opt`) and cached per
  process, indexed by page and linked to the blocks they jump to.
  `munmap`, `mprotect` and `mremap` drop only the blocks of the pages they
  change, and `fence.i` (or `riscv_flush_icache`) only those of code pages
  written since they were translated.
- A JIT: a block that runs 50 times is queued, and queued blocks are
  compiled together to one WebAssembly module (`opencpu-backend-wasm`).
  Compiled blocks jump to each other inside Wasm and return to the runtime
  only for system calls, faults, uncompiled code or the end of a slice.
  The `JitEngine` trait runs them: `WasmtimeJit` (feature `wasmtime`) on
  native hosts, the browser's own engine in a browser runtime. Compiled code
  is shared by every process running the same code (a shell starting a
  compiler a hundred times compiles it once), and past 100,000 compiled
  blocks the JIT starts over, which frees their memory.
- Guest memory: areas (VMAs) with permissions, where each 4 KiB page gets
  memory on first touch (zeroed or from the mapped file), so reserving
  gigabytes costs nothing. `brk`, `mmap` (anonymous and file, private and
  shared, `MAP_FIXED`, `MAP_FIXED_NOREPLACE`), `munmap`, `mprotect`
  (read-only, `PROT_NONE` and non-executable pages fault), `mremap`,
  `msync` (shared file pages are written back), `madvise(MADV_DONTNEED)`
  and `/proc/self/maps`. `fork` shares private pages until one side writes
  (copy-on-write); `MAP_SHARED` pages stay shared. A software TLB in front
  of the page table makes loads and stores cheap. Not yet: shared mappings
  of one file by unrelated processes see each other's writes only through
  the file (after `msync`, `munmap` or exit).
- System calls: what C programs need to start, print and exit
  (`write`, `writev`, `read`, `ioctl`, `clock_gettime`,
  `uname`, `getrandom`, `exit_group`…). Unknown ones return `-ENOSYS`.
- A terminal line discipline, like the kernel's: canonical mode with line
  editing (Backspace, Ctrl-U, Ctrl-W, Ctrl-D), echo, raw mode through
  `termios` ioctls, `\n` → `\r\n` output, the window size, and Ctrl-C /
  Ctrl-\ / Ctrl-Z as `SIGINT` / `SIGQUIT` / `SIGTSTP`. Hosts only pass raw
  keystrokes and bytes.
- Pseudo-terminals: `/dev/ptmx` and `/dev/pts/N` with the same line
  discipline between master and slave, locking, names (`ptsname`,
  `ttyname`), window size and `SIGWINCH`, and hang-ups when either side
  closes.
- Job control: stop signals stop a process's threads until `SIGCONT`;
  parents see stops and continues through `SIGCHLD`, `wait4`
  (`WUNTRACED`, `WCONTINUED`) and `waitid`. Sessions own a controlling
  terminal (the host's, or a pseudo-terminal); background groups that
  read it get `SIGTTIN`, and those that write with `TOSTOP` or change its
  settings `SIGTTOU`. A session leader's exit hangs up its terminal, and
  orphaned groups with stopped members get `SIGHUP` and `SIGCONT`.
- Users and permissions: processes have real, effective, saved and file
  system user and group ids and supplementary groups (`setuid`,
  `setresuid`, `setfsuid`, `setgroups`…, set-user-ID programs), and the
  file calls check permission bits as Linux does for them, root included:
  directory search, read, write and execute, sticky directories, the
  rules of `chmod`, `chown` and `utimensat`, `access` with the real ids.
  The first process runs as uid and gid 1000 (`user`).
- Resources: CPU time (the host's time running each thread) in
  `getrusage`, `times` and the CPU-time clocks; resource limits inherited
  and enforced (`RLIMIT_NOFILE`, `RLIMIT_FSIZE` with `SIGXFSZ`,
  `RLIMIT_NPROC`, `RLIMIT_AS`, `RLIMIT_STACK`, `RLIMIT_CPU`); nice values,
  scheduling policies, `prctl` (names, parent-death signal, subreapers,
  `no_new_privs`), `getcpu` and CPU affinity.
- An in-memory file system: directories, files, symbolic and hard links,
  `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/tty`, loaded from a tar
  archive (ustar, GNU and pax) or mounted from an image (`Image`: an
  index read at once, files in zstd chunks the host fetches when a
  program opens, runs or maps them, through `Host::image_read`; a system
  call waits while a chunk is on its way). The tree alone saves to bytes
  holding what changed over its image (`Fs::save_files`), to keep a
  user's files between visits. File descriptors with shared offsets
  (`dup`, `fcntl`), and the file calls: `openat`, `read`/`write` and their
  `p`/`v` variants, `lseek`, `getdents64`, `stat`/`statx`, `mkdirat`,
  `unlinkat`, `renameat2`, `linkat`, `symlinkat`, `readlinkat`, `chdir`,
  `getcwd`, `fchmodat`, `utimensat`, `ftruncate`, `fallocate`, `flock`,
  `fcntl` record locks (POSIX and open file description), `sendfile`,
  `copy_file_range`, `splice`, `tee`, `preadv2`/`pwritev2`, `statfs`,
  `inotify`, file-backed `mmap`…
- Machines: `Process::boot` starts a system without a program, whose
  init adopts and reaps orphans, and the host starts programs in it
  (`spawn`, as any user, with limits), talks to them through pipes or a
  pseudo-terminal it holds (`channel_*`), learns how each ended
  (`take_exits`: status, CPU time, peak memory, the limit that ended
  it), signals them (`kill`), reads and changes files as a user with
  Linux's checks and `inotify` events (`fs_*`), watches them
  (`host_watch`), and follows every program's start and end, what the
  machine waits on and the files it read from its image
  (`take_proc_events`, `activity`, `take_image_loads`). The host can
  also start a program by forking a waiting *zygote* (`spawn_fork`), so
  an interpreter that already started answers at once. Machines are
  saved between commands like any system.
- Processes: `fork`/`vfork` (`clone`), `execve` (ELF executables and `#!`
  scripts), `exit`, `wait4`, `kill`, process groups and sessions, with the
  terminal's foreground group getting Ctrl-C. A round-robin scheduler runs
  them in turn, each with its own memory, registers, descriptors and
  working directory.
- Pipes (`pipe2`) shared across processes, with blocking, `EOF` when the
  last writer closes and `SIGPIPE`/`EPIPE` without readers.
- Event I/O, on every kind of descriptor: `ppoll`, `pselect6`, `epoll`
  (level- and edge-triggered, one-shot, nested, with signal masks),
  `eventfd` (counter and semaphore), `timerfd` (monotonic and real-time
  clocks, absolute and periodic), `signalfd`, `rt_sigtimedwait`,
  `O_NONBLOCK`/`FIONBIO` everywhere. Waiting calls are never restarted after
  a handler, as on Linux (`EINTR` even with `SA_RESTART`).
- Timers that send signals: `setitimer`/`getitimer` (`ITIMER_REAL`, what
  `alarm` uses) and POSIX timers (`timer_create`…, `SIGEV_SIGNAL`,
  `SIGEV_THREAD_ID`), whose signals carry `SI_TIMER`, the
  `sigev_value` and overruns. Not the CPU-time ones (`ITIMER_VIRTUAL`,
  `ITIMER_PROF`).
- Sockets inside the guest: Unix stream and datagram sockets bound to
  paths (socket files in the file system), to abstract names or unnamed
  (`socketpair`), and TCP and UDP over loopback (`127.0.0.0/8`, `::1`,
  IPv4 and IPv6): `socket`, `bind` (ports chosen as Linux does),
  `listen`, `accept4`, `connect` (`EINPROGRESS` when non-blocking, as
  over real TCP), `send`/`recv` and the `msg` variants, passing
  descriptors (`SCM_RIGHTS`), `SO_PEERCRED`, `shutdown`, names, options,
  and every socket in `poll`/`epoll`. Not yet: `SOCK_SEQPACKET`, raw
  sockets, an enforced backlog.
- The network beyond the guest, seen as qemu's user-mode one: the guest
  is 10.0.2.15, the host machine 10.0.2.2 and the DNS resolver 10.0.2.3
  (`/etc/resolv.conf` and `/etc/hosts` come with every file system). TCP
  connections (blocking or not, `SO_ERROR`, `EALREADY`/`EISCONN`) and UDP
  datagrams to other addresses go through the host's network calls
  (`Host::tcp_connect`, `udp_open`, `net_send`, `net_recv`, `net_poll`,
  `net_shutdown`, `net_close`), which never block; a host without a
  network answers `ENETUNREACH`. With the `host-net` feature, `HostNet`
  implements them on this machine's sockets (`std::net`), sending DNS
  queries to its resolver. `WispNet` implements them over a Wisp proxy
  (one WebSocket that the host opens, carrying many TCP and UDP
  streams), which is how the browser reaches the network.
- Connections into the guest: the host opens a TCP connection to a guest
  server (`Process::inbound_connect` on one of its `listening_ports`)
  and moves bytes with `inbound_write` and `inbound_read`. This publishes
  a port on the machine (`opencpu run -p`) or to a browser tab.
- Snapshots: the whole system (processes, threads, memory, files,
  descriptors, pipes, event descriptors, signals, timers, terminal)
  saved to bytes (`Process::snapshot`) and restored on any host
  (`Process::restore`), with monotonic time continuing where it stopped.
  Python at its prompt with its modules imported comes back in tens of
  milliseconds instead of seconds. Over an image, a snapshot refers to
  the image's unchanged files instead of carrying them
  (`Process::restore_with_image`). Not yet: open sockets.
- Signals: `rt_sigaction`, masks (`rt_sigprocmask`, `rt_sigsuspend`,
  `rt_sigpending`), handlers on a Linux-layout frame (`siginfo_t`,
  `ucontext_t`) returning through `rt_sigreturn`, so a handler can change
  where the code resumes; `SA_RESTART`/`EINTR`, `SA_RESETHAND`,
  `SA_NODEFER`; `nanosleep`.
- The `siginfo_t` Linux fills in: the sender's pid and uid for `kill`
  (`SI_USER`) and `tkill` (`SI_TKILL`), `SIGCHLD`'s child, `CLD_EXITED` or
  `CLD_KILLED` and status, `SI_KERNEL` for the terminal and `alarm`, and
  any `siginfo` a process queues with `sigqueue`/`rt_sigqueueinfo`.
  Real-time signals queue, each with its own value; standard ones
  coalesce. Handlers, `sigtimedwait` and `signalfd` all see it.
- Faults run handlers: `SIGSEGV` with the faulting address and
  `SEGV_MAPERR` or `SEGV_ACCERR` (loads, stores and instruction fetches),
  `SIGILL` and `SIGTRAP` (`ebreak`) at the instruction. Returning retries
  the instruction, so a handler can `mprotect` the page and go on, or
  move the saved `pc`. A fault that is blocked or ignored kills, as on
  Linux, and faults are delivered before other pending signals.
- `sigaltstack` with `SA_ONSTACK` handlers (nested ones stay on it, a
  thread's stack overflow is handled there, `SS_AUTODISARM`), per thread:
  new threads start without one, `fork` keeps it, `execve` drops it.
- Nothing blocks the host: a call that must wait (keyboard, pipe, child,
  timer) is retried later. When every process waits, `step` returns
  `StepStatus::Blocked` and the host waits for input or until
  `Process::timer_deadline` (how the browser waits for the keyboard).
- Static, static-pie and dynamically linked executables: the loader the
  program names (`PT_INTERP`, musl's `ld-musl-riscv64.so.1`) is mapped
  from the file system and loads the shared libraries itself through
  `openat` and file-backed `mmap`. PIEs and the loader go at fixed bases.
- `/proc`: a directory per process and `self` (`stat`, `status`,
  `cmdline`, `comm`, `maps`, `statm`, `mounts`), the system's `cpuinfo`,
  `meminfo`, `version`, `mounts`, `uptime`, `loadavg` and `stat`, and
  `readlink` of `/proc/self/exe` and `/proc/self/fd/N`; `sysinfo`,
  `sched_getaffinity`.
- Threads: `clone` with `CLONE_THREAD` (shared memory, descriptors and
  handlers; per-thread registers, TLS, signal mask and pending signals),
  `set_tid_address` and `CLONE_CHILD_CLEARTID` (what `pthread_join` waits
  on), `futex` (wait, wake, requeue, wake-op, bitsets, timeouts on either
  clock), `exit` of one thread and `exit_group` of all, `tkill`/`tgkill`,
  process signals going to a thread that does not block them, `execve`
  ending the other threads, `sched_yield`. Threads take turns between
  blocks, one at a time (no parallelism), so atomics need nothing more.
  Futexes are per process: `PTHREAD_PROCESS_SHARED` objects in memory
  shared between processes do not wake each other.
- Unhandled faults end the process with the signal Linux would send
  (`SIGSEGV`, `SIGILL`, `SIGBUS`, `SIGTRAP`).

Not yet: a process signal goes to one of its threads when sent, not to
whichever unblocks it first; snapshots refuse open pseudo-terminals and
`inotify` instances.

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
`proctest.c` does the same for processes, pipes and signals,
`sigtest.c` for fault handlers, `sigaltstack` and `siginfo`,
`socktest.c` for Unix, TCP and UDP sockets, and `nettest.c` for TCP and
UDP to an echo server on the host (with the `host-net` feature), once
directly and once through a Wisp proxy in the test (`WispNet`). With the
`wasmtime` feature (on in a workspace build, through the CLI) each test
also runs as `*_jit`, compiling every block from its first run.

`tests/busybox.rs` runs BusyBox applets (`cat`, `wc`, `grep`, `sed`, `ls
-R`, `stat`, `md5sum`, `sha256sum`…) and `busybox sh` scripts (pipelines,
`#!` scripts, `$(…)`, `trap`, `kill`) against outputs recorded from qemu,
and drives an interactive `sh` where Ctrl-C kills a `sleep` but not the
shell.
BusyBox is GPL-licensed and not committed: `tests/busybox/fetch.sh DIR`
downloads Alpine's static build, and `OPENCPU_BUSYBOX=DIR/busybox` enables
the test.

`tests/ruby.rs` runs Alpine's `ruby` (threads, fibers through
`libucontext`, JSON, YAML, OpenSSL digests) and `tests/go.rs` Alpine's Go
toolchain (`go version`, `go env`, `go doc`, `gofmt`: the Go runtime's
threads, signals and preemption) against qemu's output, fetched the same
way (`tests/ruby/fetch.sh`, `tests/go/fetch.sh`; `OPENCPU_RUBY`,
`OPENCPU_GO`).

`tests/python.rs` runs Alpine's dynamically linked `python3` (musl's
dynamic loader, libpython, sqlite, zlib, libffi through `ctypes`) against
qemu's output. `tests/python/fetch.sh DIR` downloads it into
`DIR/python.tar`; `OPENCPU_PYTHON=DIR/python.tar cargo test --release
--test python` runs it (about a minute: starting Python takes ~100 million
guest instructions in the interpreter).
