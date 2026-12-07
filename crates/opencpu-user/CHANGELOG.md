# Changelog

All notable changes to `opencpu-user` are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
crate uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Versions after 0.0.0 mark the commits where each stage was complete; 0.7.1
is the first of them published to crates.io. Every feature is checked
against the same program's output under qemu-riscv64.

## [Unreleased]

### Added

- `Process::spawn_fork` (`ForkSpec`): starts a program by forking a
  *zygote*, a process that already started and loaded what it needs and
  waits in a read. The child gets new host channels for its standard
  streams and reads the host's request on the descriptor the zygote
  waits on, then end of file; the zygote goes on waiting, and a machine
  holding one can be saved. An interpreter answers this way without
  starting over.

## [0.9.0] - 2026-12-07

### Added

- Machines (beta roadmap F1): `Process::boot` starts a system without a
  program, with an init (pid 1) that adopts orphans and reaps them, and
  `/workspace` and the default user's home made; `spawn` starts programs
  in it (`SpawnSpec`: argv, environment, working directory, user and
  group, resource limits, `Stdio::Pipes` or `Stdio::Terminal`), each in
  its own session, searching `PATH` and failing as `execve` does, and
  returning `PENDING` (`is_pending`) while files of the image are on
  their way. `spawn_spec` fills one with the machine's `BootOptions`.
- Host channels: a started program's standard streams are pipes, or a
  pseudo-terminal, whose other ends the host holds (`channel_write`,
  `channel_read`, `channel_close`, `channel_resize`, `channels_ready`),
  with the semantics of pipes and terminals (blocking, end of file,
  `SIGPIPE`, typed keys and Ctrl-C, `SIGWINCH`, hang-ups).
- Exit reports (`take_exits`, `ExitReport`): status, CPU time and peak
  memory with reaped children, and the limit that ended the program
  (`Limit::Cpu`, `FileSize`, or `Memory` after an `RLIMIT_AS` refusal);
  signals from the host (`kill`), `is_alive`.
- The host file API, acting as a user (`Who::user`) with the system
  calls' checks, errors and `inotify` events: `fs_read`, `fs_write`
  (`WriteOptions`: mode, append, parents), `fs_mkdir`, `fs_readdir`,
  `fs_stat`, `fs_remove`, `fs_rename`, `fs_chmod`, reading files of the
  image through the host.
- Host watches (`host_watch`, `host_unwatch`, `take_fs_events`,
  `FsEvent`): `inotify` watches the host holds, with paths relative to
  the watched directory, following directories as they are made or
  moved in when recursive.
- Reports for event streams: every program's start and end
  (`set_proc_events`, `take_proc_events`, `ProcEvent`), what the
  machine does and waits on (`activity`, `Activity`, `WaitReason`:
  image pieces and for which file, input, output, network, timers,
  children), and the files read from the image (`take_image_loads`).
- Snapshots of machines: init, the defaults, exits and reports not
  taken yet, and host watches are saved; a machine with a host channel
  open is refused.

- Job control (roadmap U6): stop signals stop a process until
  `SIGCONT`; `SIGCHLD` with `CLD_STOPPED` and `CLD_CONTINUED`,
  `SA_NOCLDSTOP`, `wait4` with `WUNTRACED` and `WCONTINUED`, and
  `waitid` (`WNOWAIT`, `P_PGID`). Ctrl-Z typed on a terminal stops its
  foreground group. Controlling terminals belong to sessions
  (`TIOCSCTTY`, `TIOCNOTTY`, `TIOCGSID`, `/dev/tty`); background groups
  get `SIGTTIN` and `SIGTTOU`; a session leader's exit hangs up its
  terminal; orphaned groups with stopped members get `SIGHUP` and
  `SIGCONT`.
- Pseudo-terminals: `/dev/ptmx` and `/dev/pts/N` (`Device::Ptmx`,
  `Device::PtySlave`), with `TIOCGPTN`, `TIOCSPTLCK`, `TIOCGPTPEER`,
  window sizes and hang-ups.
- Users and permissions (roadmap U9): real, effective, saved and file
  system ids and supplementary groups (`setuid`, `setgid`, `setreuid`,
  `setregid`, `setresuid`, `setresgid`, `getresuid`, `getresgid`,
  `setfsuid`, `setfsgid`, `setgroups`), set-user-ID and set-group-ID
  programs, and permission checks on every file call, as Linux makes
  them for a user and for root. `Fs::who` (a `Who`) is the user file
  system operations act for; new inodes belong to it. `/etc/passwd`,
  `/etc/group`, `/root` and `/home/user` in `Fs::new`.
- `fcntl` record locks, POSIX and open file description ones
  (`F_GETLK`, `F_SETLK`, `F_SETLKW`, `F_OFD_*`), kept in snapshots.
- `inotify` (`inotify_init1`, `inotify_add_watch`, `inotify_rm_watch`).
- `sendfile`, `copy_file_range`, `splice`, `tee`, `preadv`, `pwritev`,
  `preadv2` and `pwritev2`.
- `/proc/PID` for every process and `/proc/self` (`stat`, `status`,
  `cmdline`, `comm`, `maps`, `statm`, `mounts`), and `/proc/mounts`,
  `uptime`, `loadavg` and `stat`.
- Resources and accounting (roadmap U10): CPU time per thread and
  process in `getrusage`, `times`, `wait4`'s rusage and the CPU-time
  clocks (`clock_getcpuclockid` included); resource limits per process
  (`prlimit64` on other processes too), inherited and enforced for
  `RLIMIT_NOFILE`, `RLIMIT_FSIZE`, `RLIMIT_NPROC`, `RLIMIT_AS`,
  `RLIMIT_STACK` and `RLIMIT_CPU`; `getpriority`, `setpriority`, the
  `sched_*` policy calls, `sched_setaffinity`, `getcpu`, and `prctl`
  (`PR_SET_NAME`, `PR_SET_PDEATHSIG`, `PR_SET_CHILD_SUBREAPER`,
  `PR_SET_DUMPABLE`, `PR_SET_NO_NEW_PRIVS`).

### Changed

- The first process's user (uid and gid 1000) is now checked against
  file permissions: files owned by root with the usual modes cannot be
  written, as on Linux.
- Ctrl-C and Ctrl-\ echo as `^C` and `^\` without a newline, as Linux
  does.
- `setsid` fails with `EPERM` for a process group leader, and
  `setpgid` follows Linux's rules (the caller's session, no session
  leaders).
- `ioctl` requests are taken as 32-bit numbers, as Linux does (C
  libraries pass them sign-extended).
- `Device` has two more variants. Snapshots are format 4 (older ones
  are refused); they refuse a system with a pseudo-terminal or an
  `inotify` instance open. `Fs::save_files` leaves out the per-process
  parts of `/proc`.

## [0.8.0] - 2026-12-05

### Added

- Images (`Image`): a file system tree laid out to be read in pieces, a
  header and a zstd index (the whole tree) followed by the files'
  contents in zstd chunks of 256 KiB, identified by SHA-256.
  `Image::build` makes one from an `Fs`, `Image::open` reads the index
  (`index_end` says how many bytes to fetch), and `Image::mount` gives a
  tree whose files are read only when a program opens, executes or maps
  them. The host fetches chunks through the new `Host::image_read`
  (`None` while one is on its way: the system call waits and runs
  again). `Fs::prepare_program` reads a program and its loader in
  before it starts. Python from Alpine reads 7.4 MB of its 12.3 MB image
  to answer its first line.
- `NodeKind::Stored`: a file of the image not read yet.
- `Fs::save_files` and `Fs::load_files`: the tree alone, over its image
  holding only what changed (an unchanged BusyBox or Python tree is a
  few kilobytes), for keeping a user's files between visits;
  `Fs::generation` tells when to save again. `Fs::image`.
- Snapshots over an image refer to its unchanged files by number:
  Python at its prompt is 14.5 MB instead of 48.8 MB (2.9 MB as
  `opencpu snapshot` writes it, compressed). `Process::restore_with_image`
  restores one (`SnapshotError::NeedsImage` without it,
  `SnapshotError::Pending` while files it needs are on their way),
  `snapshot_image` names the image a snapshot needs, and
  `unpack_snapshot` decompresses one. Restoring accepts snapshots
  compressed as a zstd frame.

### Changed

- The snapshot format is version 2 (the image it needs, and the image
  files a restore needs at once, come first); version 1 snapshots are
  not read.

- Snapshots: `Process::snapshot` saves the whole system (every process
  and thread, memory with the pages processes share, the file system,
  descriptors, pipes, `epoll`, `eventfd`, `timerfd`, `signalfd`,
  signals, timers, the terminal) with a note for the host, and
  `Process::restore` goes on from it, here or on another host; monotonic
  clocks continue from the time it was saved. A system with an open
  socket cannot be saved yet (`SnapshotError`).
- `Process::waiting_for_input`: whether a thread waits for the keyboard.

- The network beyond the guest (qemu's user-mode addresses: the guest is
  10.0.2.15, the host 10.0.2.2, DNS 10.0.2.3): TCP and UDP to addresses
  outside the guest go through new `Host` calls (`tcp_connect`,
  `udp_open`, `net_send`, `net_recv`, `net_poll`, `net_shutdown`,
  `net_close`, with `NetStatus`), whose defaults answer `ENETUNREACH`.
  `HostNet` (feature `host-net`) implements them on this machine's
  sockets. Every file system starts with `/etc/resolv.conf` and
  `/etc/hosts`.
- `WispNet`: the same network calls over a Wisp proxy (version 2 with
  stream open confirmation and UDP, or version 1), for hosts without
  sockets such as the browser. The host owns the WebSocket
  (`wants_link`, `link_opened`, `link_closed`, `receive`, `take_frames`).
  OpenCPU's extension 0xF0 carries `shutdown(SHUT_WR)` as an empty DATA
  frame.
- Connections into the guest from outside: `Process::listening_ports`,
  `inbound_connect` (to a server listening on 127.0.0.1 or on every
  address), `inbound_write`, `inbound_read`, `inbound_shutdown` and
  `inbound_close`, for publishing a guest server's port.

- Local networking: Unix stream and datagram sockets bound to paths,
  abstract names or unnamed, and TCP and UDP over loopback (IPv4 and
  IPv6): `socket`, `bind`, `listen`, `accept`/`accept4`, `connect`,
  `sendmsg`/`recvmsg`, descriptors passed with `SCM_RIGHTS`,
  `SO_PEERCRED`, and the usual options, in `poll` and `epoll`. Bound
  paths are socket files (`S_IFSOCK`).

- A JIT: blocks that run 50 times are compiled in batches to WebAssembly
  (`opencpu-backend-wasm`) and run by a `JitEngine` (`Process::set_jit`,
  `set_jit_threshold`, `blocks_compiled`); `WasmtimeJit` with the
  `wasmtime` feature. The `cpu` benchmark runs 13× faster (53 s to 4.1 s).
- Compiled code is shared by every process: blocks are known by address
  and code bytes, runs are counted across processes, and a process adopts
  a block another one compiled. Past 100,000 compiled blocks the JIT
  starts over to free their code (`Process::set_jit_limit`).
- `fallocate` (grows a file; other modes `EOPNOTSUPP`) and `flock`
  (shared and exclusive locks held by the open file description, waiting
  or `EWOULDBLOCK`), which Go's linker and build cache need.
- Blocks are optimized (`opencpu-opt`) before they run.
- The translation cache is indexed by page and links blocks to their
  successors: `munmap`, `mprotect` and `mremap` drop only the blocks of the
  pages they change, and `fence.i` only those of code pages written since.
- `riscv_flush_icache` (what `__builtin___clear_cache` calls).
- Handlers for faults: `SIGSEGV` with the faulting address and
  `SEGV_MAPERR`/`SEGV_ACCERR` (loads, stores, instruction fetches),
  `SIGILL` and `SIGTRAP` at the instruction. Returning from the handler
  retries the instruction; a blocked or ignored fault kills, as on Linux.
  Faults are delivered before other pending signals.
- `sigaltstack` and `SA_ONSTACK`, with `SS_AUTODISARM`: a stack overflow
  can be handled on the alternate stack. New threads start without one,
  `fork` keeps it and `execve` drops it.
- The `siginfo_t` Linux fills in, for handlers, `sigtimedwait` and
  `signalfd`: the sender of `kill` (`SI_USER`) and `tkill` (`SI_TKILL`),
  `SIGCHLD`'s child and status, `SI_KERNEL` for the terminal and `alarm`,
  POSIX timers' `SI_TIMER` with `sigev_value` and overruns.
- Queued real-time signals, each with its own `siginfo`;
  `rt_sigqueueinfo`, `rt_tgsigqueueinfo` (`sigqueue`) and
  `rt_sigpending`.

### Changed

- `Process::blocks_translated` counts every block translated so far,
  including those dropped since (it was the cache's size, 0 at exit).

### Fixed

- A blocked signal is kept pending even when its action is to ignore it,
  so `sigwaitinfo` can take a blocked `SIGCHLD`.
- `sigaltstack` reported a disabled stack and ignored new ones.

## [0.7.1] - 2026-12-04

### Added

- `Process::syscalls_executed` and `Process::memory_usage` (bytes in use
  and reserved, in every process), and `GuestMemory::reserved_bytes`, for
  hosts that show metrics.

## [0.7.0] - 2026-12-04

### Added

- `Process::window_resized`: sends `SIGWINCH` to the terminal's foreground
  process group after the host's window size changed.
- `getgroups`: the user's own group, which `id` and others ask for.

### Fixed

- Files, directories and links the guest creates belong to its user
  (1000), not to root.

## [0.6.0] - 2026-12-04

### Added

- Threads: `clone` with `CLONE_THREAD` (shared memory, descriptors and
  handlers; per-thread registers, TLS, signal mask and pending signals),
  `set_tid_address` and `CLONE_CHILD_CLEARTID`, `exit` of one thread and
  `exit_group` of all, `execve` ending the other threads, `tkill`/`tgkill`,
  process signals going to a thread that does not block them,
  `sched_yield`. `Process::thread_count`.
- `futex`: wait, wake, requeue, cmp-requeue, wake-op, bitsets, timeouts.
- Event I/O on every kind of descriptor: `ppoll`, `pselect6`, `epoll`
  (level, edge-triggered, one-shot, nested, with signal masks),
  `eventfd`, `timerfd`, `signalfd`, `rt_sigtimedwait`, and `O_NONBLOCK`
  and `FIONBIO` everywhere.
- Timers that send signals: `setitimer`/`getitimer` and POSIX timers,
  included in `Process::timer_deadline`.
- `socketpair` (Unix stream sockets) with `send`/`recv`, which Python's
  `asyncio` needs to start.

### Fixed

- Waiting calls (the poll family, sleeps, `sigtimedwait`) are never
  restarted after a signal handler, even with `SA_RESTART`, as on Linux.
  Before, `pause()` under a `SA_RESTART` handler never returned.

## [0.5.0] - 2026-12-03

### Added

- Guest memory in areas (VMAs) with permissions, whose pages get memory on
  first touch, behind a software TLB: reserving gigabytes costs nothing.
- `PROT_NONE`, read-only and non-executable pages fault; ELF segments get
  their `p_flags`.
- `mmap` (private and shared, file and anonymous, `MAP_FIXED_NOREPLACE`,
  address hints), `mprotect`, `mremap`, `msync` with write-back of shared
  file pages, `madvise(MADV_DONTNEED)`, `mlock` and friends, and
  `/proc/self/maps`.
- `fork` shares private pages copy-on-write; `MAP_SHARED` pages stay
  shared.

### Changed

- `GuestMemory`'s API follows the new model: areas instead of mapped
  pages, `unmap` is crate-private, and `fetch_u16`/`read_cstr` take
  `&self`. `NodeKind::File` holds `Rc<Vec<u8>>`, so `mmap` no longer
  copies whole files.
- Interpreter-bound programs run 6-21% faster; the Python test went from
  142 s to 60 s.
- License: AGPL-3.0-only, also offered under a commercial license (was
  MIT).

## [0.4.0] - 2026-12-03

### Added

- Dynamically linked executables: the loader a program names
  (`PT_INTERP`, musl's `ld-musl-riscv64.so.1`) is read from the guest file
  system, mapped at its own base and started with `AT_BASE` and the
  program's `AT_ENTRY`; it loads the shared libraries itself.
- A minimal `/proc`: `cpuinfo`, `meminfo`, `version`, and `readlink` of
  `/proc/self/exe` and `/proc/self/fd/N`.
- `sysinfo` and `sched_getaffinity`.
- Alpine's Python 3 (libpython, sqlite, zlib, ctypes) runs.

## [0.3.0] - 2026-12-03

### Added

- Processes: `fork`/`vfork` (`clone`), `execve` of ELF files and `#!`
  scripts, `exit`, `wait4`, `kill`, process groups and sessions, run by a
  round-robin scheduler.
- Pipes (`pipe2`) shared across processes, with blocking, end of file and
  `SIGPIPE`/`EPIPE`.
- Signals: `rt_sigaction`, `rt_sigprocmask`, `rt_sigsuspend`, handlers on
  a Linux-layout frame returning through `rt_sigreturn`,
  `SA_RESTART`/`EINTR`, `SIGCHLD`. Ctrl-C goes to the terminal's
  foreground process group.
- `nanosleep`, `clock_nanosleep` and `ppoll`; `Process::timer_deadline`
  lets hosts sleep while every process waits.
- Keystrokes are pulled into the terminal on every step, so Ctrl-C
  reaches a running child while the shell waits for it.

## [0.2.0] - 2026-12-03

### Added

- A terminal line discipline like the kernel's: canonical line editing,
  echo, raw mode through `termios` ioctls, output processing, window size,
  and Ctrl-C/Ctrl-\ as `SIGINT`/`SIGQUIT`.
- `Process::step` and `StepStatus::Blocked`: a read that finds no input
  suspends the process instead of blocking the host.
- An in-memory file system with files, directories, symbolic and hard
  links and `/dev` devices, loadable from tar archives (ustar, GNU, pax).
- File descriptors that share offsets as on Linux, and about 40 file
  system calls (`openat`, `getdents64`, `stat`/`statx`, `renameat2`,
  `linkat`, `fcntl`, `dup3`, file-backed `mmap`…).
- Static-pie executables; the `time`/`cycle` counters for
  `rdtime`/`rdcycle`; guest instruction counts; `AT_HWCAP` reports F and
  D.
- BusyBox applets run.

## [0.1.0] - 2026-12-02

The first functional version: a static RV64 Linux executable runs as a
guest process.

### Added

- ELF loader and the initial stack as Linux builds it (`argv`, `envp`,
  auxiliary vector).
- Guest memory in 4 KiB pages, with `brk` and anonymous `mmap`.
- About 40 Linux system calls answered in place of a kernel.
- Faults end the process with the signal Linux would send.
- The `Host` trait: the only way to the outside world (terminal, clocks,
  randomness).

## [0.0.0] - 2026-12-02

### Added

- The crate name, reserved on crates.io (no functionality).

[Unreleased]: https://github.com/atlanticsh/OpenCPU/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.9.0/crates/opencpu-user
[0.8.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.8.0/crates/opencpu-user
[0.7.1]: https://github.com/atlanticsh/OpenCPU/tree/v0.7.0/crates/opencpu-user
[0.7.0]: https://github.com/atlanticsh/OpenCPU/tree/06795b2/crates/opencpu-user
[0.6.0]: https://github.com/atlanticsh/OpenCPU/tree/528b2a6/crates/opencpu-user
[0.5.0]: https://github.com/atlanticsh/OpenCPU/tree/7d02ef4/crates/opencpu-user
[0.4.0]: https://github.com/atlanticsh/OpenCPU/tree/5824fb5/crates/opencpu-user
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/f2b5b80/crates/opencpu-user
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/3053101/crates/opencpu-user
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/477cd89/crates/opencpu-user
[0.0.0]: https://crates.io/crates/opencpu-user/0.0.0
