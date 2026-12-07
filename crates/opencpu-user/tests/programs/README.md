# opencpu-user test programs

Static RV64 Linux executables run by `tests/run.rs`, with the stdout
(`.out`), stderr (`.err`) and exit status (`.status`) they produce under
qemu-riscv64. `build.sh` rebuilds them.

- `args.s`: prints its arguments and `AT_PAGESZ`, to check the initial stack.
- `illegal.s`: an unsupported instruction, which must end in `SIGILL`.
- `machtest.s`: what `tests/machine.rs` needs from a program, by mode
  (`argv[1]`): spin under `RLIMIT_CPU`, write past `RLIMIT_FSIZE`, die
  after an `RLIMIT_AS` refusal, outlive its parent, write 128 KiB, stay
  in the background, report a terminal's size and pending `SIGWINCH`,
  watch a directory with `inotify`, read a file, wait as a zygote on its
  own pipe. Its results depend on the limits and the host's channels, so
  it has no `.out`; each mode but the zygote (which only a host's fork
  wakes) was checked under qemu-riscv64 (`SIGXFSZ`, `SIGPIPE`, the
  winsize and echo on a real pseudo-terminal, the `inotify` records).
- `hello.c`: C with musl's stdio, `malloc`, string functions and 64-bit
  arithmetic.
- `fstest.c`: the file system, in an empty directory: create, append,
  seek, `pread`, `dup`, links, rename, unlink of an open file,
  directories, `/dev` files, `fallocate`, and `flock` between descriptors
  and processes.
- `proctest.c`: processes, pipes and signals: `fork`, `vfork` + `execve`
  (of itself), `wait`, `dup2`, `SIGPIPE`, handlers, masks, `sigsuspend`,
  `EINTR`, `SIGCHLD`, process groups.
- `memtest.c`: memory: an 8 GiB reservation, sparse use of 1 GiB,
  permission faults, `mprotect`, `mremap`, private and shared memory across
  `fork`, private and shared file mappings, `msync`, `madvise`,
  `/proc/self/maps`, code written at run time, `brk`.
- `threadtest.c`: threads: create/join, mutexes and atomics under
  contention, condition variables, semaphores, barriers, rwlocks,
  `pthread_once`, thread-local storage, timed waits, 50 threads,
  `pthread_kill`, per-thread masks, `exit`/`fork` in threaded processes.
- `sigtest.c`: signals in depth: handlers for `SIGSEGV` (null, unmapped,
  `PROT_NONE`, read-only and non-executable pages), `SIGILL` and
  `SIGTRAP` with `si_addr`/`si_code`, fixing a fault and returning,
  faults that kill when blocked or ignored, stack overflow handled on
  `sigaltstack`, `SA_ONSTACK` and nesting, the `siginfo` of `kill`,
  `tkill`, `sigqueue`, `SIGCHLD`, `SIGPIPE` and timers, queued real-time
  signals through handlers, `sigtimedwait` and `signalfd`, and a
  spinning thread preempted by `SIGURG` (how Go preempts goroutines).
- `socktest.c`: local networking, in an empty directory: Unix stream
  sockets on paths (bind, listen, accept, connect, names, errors, a child
  connecting), the abstract namespace, Unix datagrams (addresses,
  truncation, connected sockets), passing a descriptor to a child with
  `SCM_RIGHTS`, `SO_PEERCRED`, TCP over loopback (ephemeral ports,
  `EADDRINUSE`, a write larger than the buffers, `shutdown`,
  `ECONNREFUSED`), non-blocking connect and `epoll`, UDP, and IPv6.
- `nettest.c`: the network beyond the guest, against an echo server on
  the host (`echo-server.py` under qemu, at 127.0.0.1; a Rust one in
  `tests/run.rs`, reached at 10.0.2.2): blocking and non-blocking TCP
  connections, refused ones (`SO_ERROR`), peeking, `shutdown`,
  edge-triggered `epoll`, a megabyte echoed with both directions full,
  and UDP (truncation, connected sockets). `tests/run.rs` runs it twice:
  on this machine's sockets (`HostNet`) and through a Wisp proxy that
  lives in the test (`WispNet`), as in the browser; both must print what
  qemu printed.
- `evtest.c`: event I/O and timers: `eventfd`, `timerfd`, `signalfd`,
  `epoll` (level, edge, one-shot, nested), `poll`, `select`, `O_NONBLOCK`,
  `socketpair`, `setitimer`, POSIX timers, `sigtimedwait`.
- `restest.c`: resources and accounting, as an ordinary user: resource
  limits and what they enforce (`RLIMIT_NOFILE`, `RLIMIT_FSIZE` with
  `SIGXFSZ`, `RLIMIT_NPROC`, `prlimit` on a child), CPU time (`getrusage`
  for the process, a thread and children, `times`, `wait4`, the CPU-time
  clocks), nice values, `prctl` (names, parent-death signal, subreapers),
  `getcpu`, affinity and scheduling policies.
- `permtest.c`: users and permissions, as an ordinary user in an empty
  directory: the `set*id` calls, permission bits on `open`, `access`,
  `execve` and directories, `chmod`/`chown`/`utimensat` rules, the
  set-user-ID bit dropped by a write, set-group-ID directories, and
  `/proc` (`self/stat`, `self/status`, `self/cmdline`, another process's
  `stat` asleep and as a zombie, `mounts`, `uptime`, `loadavg`).
- `iotest.c`: in an empty directory, `sendfile`, `copy_file_range`,
  `splice`, `tee`, `preadv`/`pwritev` and the `v2` calls, `inotify`,
  `fcntl` record locks between processes (and open file description
  locks), and `statfs`.
- `jobtest.c`: job control and pseudo-terminals: stopping and continuing,
  `wait4` and `waitid` reports, `SIGCHLD` codes, handled and ignored stop
  signals, `SIGCONT` discarding a pending stop, `/dev/ptmx` and
  `/dev/pts`, sessions and controlling terminals, Ctrl-C and Ctrl-Z typed
  on the master, `SIGTTIN`/`SIGTTOU` for background groups, `SIGHUP` when
  the session leader exits, and hang-ups.

## Third-party code in `hello.elf`

`hello.elf`, `interact.elf`, `fstest.elf`, `proctest.elf`, `memtest.elf`, `threadtest.elf`, `evtest.elf`, `sigtest.elf`, `socktest.elf`, `nettest.elf`, `restest.elf`, `permtest.elf`, `iotest.elf` and `jobtest.elf` are statically linked with:

- **musl libc** 1.2.6 (Alpine package `musl-dev` 1.2.6-r3; 1.2.6-r7 for
  `restest`, `permtest`, `iotest` and `jobtest`), MIT license:
  Copyright © 2005-2020 Rich Felker, et al. See
  <https://git.musl-libc.org/cgit/musl/tree/COPYRIGHT>.
- **LLVM compiler-rt builtins** 22.1.3 (Alpine package `compiler-rt`
  22.1.3-r0; 23.1.6-r0 for the same four), Apache License 2.0 with LLVM
  Exceptions. See
  <https://github.com/llvm/llvm-project/blob/main/compiler-rt/LICENSE.TXT>.
