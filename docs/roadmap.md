# OpenCPU roadmap

The roadmap of OpenCPU itself: the CPU core (decoders, lifters, IR,
optimizer, interpreter, JIT), user mode and the CLI. It keeps the current
state, what comes next, the completed work with its measured results and
the backlog.

OpenCPU is the open source engine under Atlantic's runtime, the product
that runs it in browsers ("the native execution layer for the web",
through the `opencpu` SDK on npm). That product, its browser runtime,
images, gateway and roadmap are Atlantic's and developed apart from this
repository; what it needs from the engine shows up here as user-mode and
performance work, and is decided here in the open.

Keep the **architecture general and deliver working features end to end**.
Every user-mode change ends with a real program working and a test that
compares its output with real Linux under qemu-riscv64.

## Current state (2026-12-09)

| Area | State |
|---|---|
| CPU | Full RV64GC (I, M, A, F, D, C, Zicsr, Zifencei). The decoder was checked against `llvm-mc` and the official riscv-tests pass |
| Execution | IR interpreter with an optimizer and a **Wasm JIT** that turns hot blocks into WebAssembly modules (wasmtime in the CLI, the browser's engine on the web), shared by every process. Integer code takes 2.8× qemu's time in the CLI; in the browser the JIT takes 2.6–21× qemu's native time (median about 7×) |
| Snapshots | Save and restore the whole system (`Process::snapshot`, `opencpu snapshot`, `run --snapshot`), machines included, over on-demand images; a host can fork a waiting process (`Process::spawn_fork`), which lets an interpreter that already started answer at once. Python from a snapshot answers in 257 ms in a browser |
| Binaries | Static, static PIE and **dynamic** ELF (`ld-musl` + `.so`) |
| Processes | `fork`/`vfork`, `execve` (ELF and `#!`), `wait4` and `waitid`, process groups, sessions and controlling terminals, job control (stops, `SIGCONT`, background groups), round-robin scheduling |
| Users and resources | Real, effective, saved and file-system ids, permission checks as Linux makes them (uid 1000 by default, root too), resource limits enforced, CPU time accounting, `prctl` |
| Threads | `clone` with `CLONE_THREAD`, full `futex`, TLS, `pthread_join`, per-thread signals and `exit_group`. Threads run one at a time |
| Signals | Handlers, masks, `sigsuspend`, `SA_RESTART`/`EINTR`, fault handlers with `si_addr`, `sigaltstack`, full `siginfo`, queued real-time signals |
| Memory | Areas (VMAs) with permissions, pages on first access, `mprotect`, `mremap`, `MAP_SHARED` writeback, copy-on-write on `fork`, a software TLB |
| Files | In-memory file system from tar or an on-demand image, changes saved separately; pipes, `/dev` with `ptmx` and `pts`, `/proc` per process, `inotify`, record locks, `sendfile`/`splice`/`copy_file_range`, a terminal line discipline and pseudo-terminals |
| Event-driven I/O | `epoll`, `poll`/`select`, `eventfd`, `timerfd`, `signalfd`, `sigtimedwait`, `setitimer` and POSIX timers, `O_NONBLOCK` throughout |
| Networking | Unix sockets and loopback TCP/UDP inside the guest; outside through the host's sockets (CLI) or a Wisp proxy over WebSocket (browser); guest servers reachable from a tab or published by the CLI |
| Real programs | BusyBox, C with musl and pthreads, **Alpine Python 3.14**, **Ruby 4.0** and **Go 1.27** (`go build` in 17.5 min) |
| Machines | A system booted without a program (`Process::boot`): the host starts programs as any user with limits, talks to them through pipes or a pseudo-terminal, gets exit reports, reads and changes files as a user, watches them, follows every program's start and end and what the machine waits on, and snapshots it between commands |


## Decisions that shape the work

1. **Guest threads run one at a time.** The threads of a process are
   tasks in one scheduler: simple, deterministic, no shared memory
   between workers. Parallel execution comes later if measurements show a
   benefit.
2. **Images use riscv64 Alpine (musl)** as the reference: real packages
   as distributed. Other architectures are separate work (the backlog's
   other guests).
3. **Languages with their own JIT** (Node.js, Java, .NET) are better run
   by a JIT native to the host than emulated: Node.js on the browser's own
   V8 is the product's plan; `-Xint` gives compatibility for Java.
4. **Nothing may block the host**, and the host is reached only through
   the `Host` trait: what makes browsers possible.

## Next

The engine work in progress or due, in order:

| Work | What | State |
|---|---|---|
| Release `opencpu-user` 0.10 | `Process::spawn_fork` (forking a waiting process for the host) | done, not released |
| Guest servers for previews | Responses streamed as they come, raw TCP into the guest for upgraded connections (WebSockets), absolute paths outside a preview's scope (U8 part 2) | 🟡 |
| Python's cold start | The first command of a fresh Python faster: first-tier compilation, compiling hot blocks right after a restore (P6), on-demand pages for mapped files | ⬜ |
| User mode for Node.js on V8 | What a Node.js layer outside the emulator needs from the process table and file system (processes it starts, `child_process` into the guest) | ⬜ |
| Packages that need more of Linux | Whatever `pip install` of native packages, `apk add` and the languages' tools hit, checked against qemu | ⬜ |

## Completed epics

Work done before this breakdown, with its measured results. Each line
was a deliverable of the earlier workstreams.

### Linux compatibility (U)

| # | Deliverable | Enabled | Size |
|---|---|---|---|
| U1 | ✅ Dynamic linking, minimal `/proc`, `sysinfo`, `sched_getaffinity` | Python and nearly every Alpine package | — |
| U2 | ✅ **On-demand memory (VMAs)**. `mmap` reserves address space and pages are allocated on first access. Per-page permissions (`PROT_NONE`, read-only, executable), working `mprotect`, `mremap`, `MAP_SHARED` file writeback, `madvise(DONTNEED)`, `/proc/self/maps` | Go and Java (which reserve GBs of address space), guard pages, programs that detect W^X | M |
| U3 | ✅ **Threads**. `clone` with `CLONE_VM`/`CLONE_THREAD`/`CLONE_SETTLS`/`CLONE_CHILD_CLEARTID`, address space shared across tasks, `futex` (wait/wake/requeue, bitset, timeout), `set_tid_address`, thread `exit`, `tgkill`, per-thread signals, and `exit_group` terminating every thread | Ruby, Go, Java, Rust, Python with `threading`, threaded OpenSSL/sqlite, `make -j` | L |
| U4 | ✅ **Event-driven I/O and timers**. `epoll`, `eventfd`, `timerfd`, `signalfd`, `select`/`pselect6`, `poll` for all fd types, `alarm`/`setitimer`/`timer_create`, and consistent `O_NONBLOCK` throughout | Event loops (asyncio, libuv, Go netpoller, Ruby, PHP-FPM), `timeout`, `watch` | M |
| U5 | ✅ **Full signal support**. Fault handlers (`SIGSEGV` with `si_addr` and `SEGV_MAPERR`/`SEGV_ACCERR`, `SIGILL`, `SIGTRAP`). A blocked or ignored fault terminates execution. Working `sigaltstack` with `SA_ONSTACK` handles stack overflow on the alternate stack. `siginfo` for `kill`/`tkill`/`sigqueue`/`SIGCHLD`/timers, queued real-time signals, and preemption of a looping thread with `SIGURG`. RISC-V division by zero does not raise `SIGFPE` | Go (nil pointers trigger a panic), the JVM, programs that handle faults | M |
| U6 | ✅ **Job control and PTYs**. Stop signals (`SIGSTOP`, `SIGTSTP`, `SIGTTIN`, `SIGTTOU`) stop every thread of a process until `SIGCONT`, which discards pending stops (and a stop discards a pending `SIGCONT`); parents see it through `SIGCHLD` (`CLD_STOPPED`, `CLD_CONTINUED`), `wait4` (`WUNTRACED`, `WCONTINUED`) and the new `waitid` (`WNOWAIT`). Ctrl-Z on a terminal stops the foreground group. Sessions own their controlling terminal (`setsid`, `TIOCSCTTY`, `TIOCNOTTY`, `/dev/tty`); background groups reading get `SIGTTIN` (`EIO` when ignored) and writing with `TOSTOP` or changing settings get `SIGTTOU`. A session leader's exit hangs up its terminal (`SIGHUP` and `SIGCONT` to the foreground group), and orphaned groups with stopped members get the same. `/dev/ptmx` and `/dev/pts/N` give pseudo-terminals (`posix_openpt`, `unlockpt`, `ptsname`, `ttyname`, window size with `SIGWINCH`, hang-ups on either side). **Measured.** `jobtest.c` produces identical output to qemu, with and without the JIT. Not yet tried: BusyBox `fg`/`bg`/`jobs`, `script`, `tmux`, `vim :terminal`; snapshots refuse an open pseudo-terminal | Full interactive shells and editors | M |
| U7 | ✅ **Local networking**. AF_UNIX `socket` (stream, dgram, `socketpair`, pathname and abstract addresses, fd passing with `SCM_RIGHTS`, `SO_PEERCRED`) and AF_INET/AF_INET6 over loopback (`bind` with ephemeral ports, `listen`/`accept4`/`connect`, `sendmsg`/`recvmsg`, socket options) inside the system. **Measured.** `socktest.c` produces identical output to qemu. Python starts an `http.server` in a thread and queries it with `urllib` at 127.0.0.1 (44 s, almost all spent importing HTTP modules). Pending work (backlog): `SOCK_SEQPACKET` and enforcing the backlog | Servers and clients in the same sandbox, databases (sqlite already works, Postgres and Redis need this), web app tests | L |
| U8 | 🟡 **External networking**, parts 1 and 2 locally (the rest: guest servers for previews, under *Next*). Nonblocking network calls in the `Host` trait (`tcp_connect`, `udp_open`, `net_send`, `net_recv`, `net_poll`, `net_shutdown`, `net_close`) and `HostNet` on top of `std::net`, using qemu's user-network addresses (guest 10.0.2.15, host 10.0.2.2, DNS 10.0.2.3 forwarded to the host resolver, with `/etc/resolv.conf` and `/etc/hosts` in every file system). **Measured.** `nettest.c` (blocking and nonblocking TCP, refusal with `SO_ERROR`, edge-triggered `epoll`, 1 MB echo with both directions saturated, UDP) produces identical output to qemu in tests and in the CLI (0.2 s). The CLI uses 0.08 s of CPU while waiting 2 s for the network. Over the public internet, CLI `busybox nslookup` and `busybox wget` for example.com take 0.06 s each. Alpine Python resolves names, downloads over HTTP and opens HTTPS with the guest's OpenSSL (including pypi.org) in 3.6 s, plus 31 s to start and import `ssl`. Part 2: `WispNet` forwards the same calls over a WebSocket opened by the host using a [Wisp](https://github.com/MercuryWorkshop/wisp-protocol) proxy (v2 with open acknowledgments and UDP, plus OpenCPU's 0xF0 extension for half-closing). `proxy/` contains a server (a Cloudflare Worker using `connect()` and a Bun development server) with DNS over HTTPS and port and origin allowlists. External connections enter the guest through `Process::inbound_connect`. The CLI publishes ports (`-p 8080:8000`), and the playground opens guest servers in a tab (`port/8000/`, through a Service Worker that forwards HTTP to the guest worker). **Measured.** `nettest.c` over Wisp (with an in-test proxy) produces identical output to qemu. In the browser, `nslookup` and `wget` for example.com work through the Bun proxy, and a page served by the guest's `nc -l` opens in a tab. In the CLI, Alpine's `python3 -m http.server` published with `-p` answers the host's `curl` in 20–54 ms per request (ready after 45 s of Python startup) | `pip install`, `gem install`, `go get`, `cargo fetch`, opening a development app in a tab | L |
| U9 | ✅ **File system fidelity**. Credentials (`setuid`, `setreuid`, `setresuid`, `setfsuid`, the group calls, `setgroups`, set-user-ID programs) and permission checks as Linux makes them for a user and for root: search, read, write and execute bits, sticky directories, `chmod`/`chown`/`utimensat` rules, `access` with the real ids, set-group-ID directories, writes dropping the set-user-ID bit. Processes run as uid 1000 (`user`) by default; `/etc/passwd`, `/etc/group`, `/root` and `/home/user` come with every tree. `fcntl` record locks (POSIX and open file description, split, merged, waited for, released on close and exit), `inotify` (create, open, access, modify, attributes, close, moves with cookies, delete, one-shot watches), `statfs` per file system, `sendfile`, `copy_file_range`, `splice`, `tee`, `preadv`/`pwritev` and the `v2` calls. `/proc` has a directory per process (`stat`, `status`, `cmdline`, `comm`, `maps`, `statm`, `mounts`) and the system's `mounts`, `uptime`, `loadavg` and `stat`. **Measured.** `permtest.c` and `iotest.c` produce identical output to qemu; the BusyBox, Python and Ruby suites still pass with permissions enforced. Not yet (backlog): `IN_DELETE_SELF` waits for the last close; `/proc/PID/fd` and `environ` | Package managers (`apk`, `pip`, `npm` with locks), build tools, file watchers | M |
| U10 | ✅ **Resources and accounting**. CPU time per thread and process (the host's time running their slices) in `getrusage` (self, thread, children), `times`, `wait4`'s rusage and the CPU-time clocks, including `clock_getcpuclockid`. Resource limits (`getrlimit`, `setrlimit`, `prlimit64`, also on other processes) inherited and enforced: `RLIMIT_NOFILE` on every call that makes a descriptor, `RLIMIT_FSIZE` with `SIGXFSZ`, `RLIMIT_NPROC`, `RLIMIT_AS` on `mmap`/`brk`/`mremap`, `RLIMIT_STACK` for a new program's stack, `RLIMIT_CPU` with `SIGXCPU`. Nice values (`getpriority`/`setpriority`), scheduling policies, `prctl` (names, parent-death signal, child subreapers, dumpable, `no_new_privs`), `getcpu`, `sched_setaffinity`. **Measured.** `restest.c` produces identical output to qemu. System time is always 0 | `time`, benchmarks, programs that tune themselves | S |

### Performance (P)

| # | Deliverable | Gain | Size |
|---|---|---|---|
| P1 | ✅ Fast memory. A software TLB fronts a fast-hashed page table, loads and stores bypass the generic path, and the block cache uses fast hashing. **Measured.** Compute-only programs ran 6–21% faster, leaving the interpreter as the bottleneck. The Python test ran 2.4× faster (142 s → 60 s) by avoiding whole-file copies on every `mmap` | 1.5–2× in the interpreter | S |
| P2 | ✅ Block chaining and per-page translation caching, with fine-grained invalidation (`munmap`, `mprotect`, `mremap` per page, and `fence.i` limited to code pages that were written to). **Measured.** Interpreter performance stayed flat because operations dominate the cost. This work provides the foundation for the JIT | Fewer dispatches and a foundation for the JIT | M |
| P3 | ✅ IR optimizations (`opencpu-opt`). Register forwarding, constant propagation, dead register writes (preserving precise faults) and dead code. **Measured.** 1.3× faster in the interpreter (`cpu` 53→40 s, `fp` 14.3→11.2 s). The hash loop went from 39 to 26 operations | 1.5–3× | M |
| P4 | ✅ **Wasm JIT** (`opencpu-backend-wasm`). Blocks executed 50 times are compiled in batches, with one module per batch, registers in locals and tail calls between blocks. **Measured.** `cpu` 53→4.4 s (2.8× qemu's time), `sha256sum` 152×→7× qemu's time, `fp` 9× qemu's time. In the browser, `cpu` runs in 6.4 s | 10–30× speedup | L |
| P6 | ✅ **Snapshot and restore**. `Process::snapshot` saves the entire system (all processes and threads, memory including pages shared between processes, file system, descriptors, pipes, `epoll`/`eventfd`/`timerfd`/`signalfd`, signals, timers and terminal) in a custom format. `Process::restore` resumes it with monotonic clocks continuing where they left off. The translation cache and JIT code are rebuilt. `opencpu snapshot` runs the program in a virtual terminal with a clean environment until it asks for keyboard input. It first types any input supplied by `--type`, then saves the snapshot. `opencpu run --snapshot` and `GuestProcess.fromSnapshot` resume it. **Measured.** Alpine Python 3.14 with `json`, `ssl` and `sqlite3` imported produces a 53.8 MB snapshot (19 MB with gzip, 15 MB with zstd, compared with 13.6 MB for the gzip-compressed tar image alone). It restores in 42 ms in the CLI and 15–50 ms in the browser. From CLI launch to the first response, it takes 0.101 s, compared with 15.8 s from scratch and 2.7 s in qemu-riscv64 (27× faster than qemu, `bench/python.py`). On top of an image (B6), the snapshot records only changes and is 4.0 MB. Snapshots reject open sockets. Compiling hot blocks immediately on restore is still pending (backlog), so the first input at the REPL still goes through the interpreter | Python ready in milliseconds | M |
| P7 | ✅ Cross-process JIT. Blocks are keyed by address and code bytes, and all processes share execution counts and compiled code. When the number of compiled blocks exceeds 100,000, the JIT resets and releases memory. With `fallocate` and `flock`, `go build` completes. **Measured.** `go build` for a program with goroutines completes in **17.5 min** (previously it exceeded 2 GB and still had not completed after 1 h, compared with 1.3 GB now. qemu takes 1.5 min on 12 cores, or 5.4 min of CPU time). Twenty `gofmt` runs went from 3.8 s to 2.0 s | Build tools and shells that run many programs | M |

### Machines for hosts

| # | Deliverable | Enabled | Size |
|---|---|---|---|
| F1 | ✅ **Machines** (`opencpu-user` 0.9.0, 2026-12-07). `Process::boot` starts a system without a first program (init adopts and reaps orphans); the host starts programs as any user with limits (`spawn`), talks to them through pipes or a pseudo-terminal it holds (channels), gets exit reports with CPU time, peak memory and the limit that ended them, signals them, reads and changes files as a user with Linux's checks and `inotify` events, watches them, follows every program's start and end, what the machine waits on and the files it loads from its image, and saves the machine between commands. **Measured.** 48 machine tests (with JIT variants) and the BusyBox machine tests | An SDK that runs commands, terminals and files from a page | L |
| F3-E8 | ✅ **Forking a waiting process** (`Process::spawn_fork`, unreleased). The host forks a process waiting in a read; the child gets new channels and the request on the descriptor its parent waits on, and a machine holding the parent can be saved. **Measured.** A Python that started once answers `print(2+2)` in 150–220 ms per command instead of about 3.8 s | Interpreters that answer at once | M |

## Backlog

Not scheduled yet; each becomes an epic of its own when it is.

| Item | From | Notes |
|---|---|---|
| Cranelift for the native CLI | P5 | Parity with qemu outside the browser; a separate native runtime |
| Traces and the TLB inlined in generated code | P4 | Larger compiled regions, cheaper memory access |
| Compiling hot blocks right after a restore | P6 | The REPL's first input interpreted today |
| `SOCK_SEQPACKET`, an enforced `listen` backlog | U7 | |
| `IN_DELETE_SELF` after the last close; `/proc/PID/fd` and `environ` | U9 | |
| BusyBox `fg`/`bg`/`jobs`, `script`, `tmux`, `vim :terminal` checked | U6 | |
| Parallel guest threads (one worker per thread) | Decision 3 | After measurements |
| System mode (`opencpu-system`) | vision | A full RISC-V `virt` machine booting Linux |
| Vector operations in the IR | [CPU requirements §10](cpu-requirements.md#10-simd--vectors) | Per-lane arithmetic, shuffles, reductions and saturation on 128-bit vectors, mapped to Wasm SIMD128; through the interpreter, optimizer and backends. A prerequisite of both guests below (NEON, SSE2), and later of RVV |
| AArch64 guest | vision | First of the two. The IR covers scalar code (NZCV as registers, exclusives with the LR/SC technique, LSE through `AtomicRmw`/`AtomicCas`). It still needs NEON (vector operations), a NaN-propagation mode for `Op::Float` (Linux runs with `FPCR.DN=0`), `FMIN`/`FMAX` that propagate NaN, `FRINT*`, FP16, NaN → 0 in conversions, and a cheap `RBIT`. User mode reuses almost all its system calls (both use the asm-generic table); it needs an `Arch` seam for the lifter, registers, TLS, the signal frame and the vDSO `rt_sigreturn` trampoline, `HWCAP` and the snapshot. Tested against `qemu-aarch64` and `llvm-mc` |
| x86-64 guest | vision | After AArch64, when binaries that exist only for x86 are wanted (Alpine already builds everything for riscv64). Needs a variable-length decoder, lazy flags (six flags written by most instructions), x87 80-bit floats (musl's `printf` formats every float as `long double`), SSE2 from the first program (`CPUID` advertising x86-64 v1 only), x86 NaN and conversion rules, writes to translated code detected without a flush instruction, and its own system call table and `stat` layout. Atomics and the TSO memory model are easier than on RISC-V |

**Other guests.** Vector operations come first, then AArch64, then
x86-64. Until then, changes to the IR keep room for them: no new
RISC-V-only choices in shared semantics (such as more operations fixed
to the canonical NaN), and no `Arch` abstraction in user mode before a
second architecture shows where it belongs.

## Validation

- **Compare against real Linux.** Run the same binary under qemu-riscv64
  for each new test and compare stdout, stderr and exit status, as in
  `tests/run.rs`, `tests/busybox.rs` and `tests/python.rs`.
- **Run growing subsets of external suites.** `libc-test` (musl), LTP
  system call tests, the BusyBox and CPython suites, `go test` for Go's
  standard library.
- **Benchmark each performance story.** Measure against qemu-riscv64 on
  the same machine, old and new builds alternately, and record the
  numbers here.
- **Keep large packages outside the repository.** Download packages such
  as BusyBox and Python with scripts (`tests/*/fetch.sh`) and enable them through environment variables, for licensing
  and size reasons.

## Technical risks

| Risk | Mitigation |
|---|---|
| Wasm32 memory (4 GiB total) | Pages allocated on use (U2), lean images, Memory64 when browsers support it |
| Sequential guest threads make Go and Java slow | Acceptable for now; workers with shared memory later |
| Languages with their own JIT inside the emulator | `-Xint` for compatibility; Node runs on V8 instead (decision 1) |
