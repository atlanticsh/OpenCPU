# User-mode roadmap

This roadmap covers the work from the current state until the **lightweight
model** (`opencpu-user`) can run major languages with their interpreters,
package managers, tests and development servers. It details the user-mode
work in phases 1, 2a and 3 of the [project roadmap](vision.md#roadmap). The
full model (system mode) has its own roadmap.

The [roadmap to beta 1.0](beta-roadmap.md) orders this work, the Node SDK,
Node.js and the example products into phases with exit criteria; this
document keeps the detail of each workstream.

Keep the **architecture general and deliver working features end to end**.
Each step ends with a real program working and a test that compares its
output with real Linux under qemu-riscv64, as we do today.

## Current state (2026-12-05)

| Area | State |
|---|---|
| CPU | Full RV64GC (I, M, A, F, D, C, Zicsr, Zifencei). The decoder was checked against `llvm-mc` and the official riscv-tests pass |
| Execution | IR interpreter with an optimizer and a **Wasm JIT** that turns hot blocks into WebAssembly modules (wasmtime in the CLI, the browser's engine on the web). Integer code takes 2.8× qemu's time (`cpu`: 220 million instructions/s), and floating-point and memory workloads take 6–9× (helpers) |
| Snapshots | Save and restore the whole system (`opencpu snapshot`, `run --snapshot`, `GuestProcess.fromSnapshot`). Python with modules already imported resumes in tens of milliseconds |
| Binaries | Static, static PIE and **dynamic** ELF (`ld-musl` + `.so`) |
| Processes | `fork`/`vfork`, `execve` (ELF and `#!`), `wait4`, groups and sessions, and round-robin scheduling |
| Threads | `clone` with `CLONE_THREAD`, full `futex` (wait/wake/requeue/wake-op, bitset, timeout), TLS, `pthread_join`, per-thread signals and `exit_group`. Threads run one at a time |
| Signals | Handlers, masks, `sigsuspend`, `SA_RESTART`/`EINTR`, `SIGCHLD`, `SIGPIPE`, Ctrl-C for the foreground group, fault handlers (`SIGSEGV`/`SIGILL`/`SIGTRAP` with `si_addr` and `si_code`), `sigaltstack` and `SA_ONSTACK`, full `siginfo` (`si_pid`, `si_status`, `si_value`), queued real-time signals and `sigqueue` |
| Memory | Areas (VMAs) with permissions and pages allocated on first access, `mprotect`, `mremap`, file writeback for `MAP_SHARED`, `madvise`, `/proc/self/maps`, copy-on-write on `fork`, and a software TLB |
| Files | In-memory file system loaded from tar or an on-demand image (`opencpu image`), with changes saved separately (`Fs::save_files`). Pipes, `ppoll`, `/dev`, minimal `/proc`, and a terminal line discipline |
| Event-driven I/O | `epoll` (level, edge, one-shot), `poll`/`select`, `eventfd`, `timerfd`, `signalfd`, `sigtimedwait`, `setitimer` and POSIX timers, with `O_NONBLOCK` throughout |
| Networking | Unix sockets (stream and datagram, pathname and abstract addresses, `socketpair`, fd passing) and loopback TCP/UDP (IPv4 and IPv6), supported by `poll`/`epoll`. External networking in the CLI uses the host's TCP and UDP, with DNS at 10.0.2.3 and the host at 10.0.2.2 as in qemu. The browser uses a Wisp proxy over WebSocket and DNS over HTTPS. Guest servers open in a tab (`port/N/`, through a Service Worker) or are published by the CLI (`-p`) |
| Real programs | BusyBox (applets and interactive `sh`), C with musl and pthreads, **Alpine Python 3.14** (sqlite, zlib, ctypes, subprocess, `threading`, `asyncio`), **Ruby 4.0** (threads, fibers, JSON, YAML, OpenSSL) and **Go 1.27** (`go`, `gofmt`, `go doc` and programs with goroutines, timers, nil pointer `panic` and preemption). `go build` compiles and runs the program inside the guest in 17.5 min |
| Browser | Wasm, a Web Worker and a React terminal. The BusyBox shell reads its file system image through range requests and keeps user files in OPFS (`vi`, pipes, Ctrl-C and resizing). Python runs from a snapshot on top of its image, and interactive C programs run too |

Reaching full support requires further work on **networking, Linux fidelity,
browser integration and JIT performance**.

## Decisions that shape the roadmap

1. **Node.js runs directly in the browser's V8.** Emulating the `node`
   binary would put a JIT engine inside an interpreter, the worst case for
   performance. A JS layer implements the Node APIs (`fs`, `child_process`,
   `process`, `net`) on top of the **same** file system and process table
   as `opencpu-user`. An emulated `sh` that runs `node` enters that layer,
   while `child_process.spawn("python3")` enters the emulator. Native
   addons (`.node`) require Wasm versions, as in WebContainers.
2. **The same rule applies to other languages with their own JIT** (Java,
   .NET). Interpreted mode (`-Xint`) can provide compatibility, while
   practical performance requires our JIT or a browser-native alternative
   (such as a CheerpJ-like approach for Java, outside the current scope).
3. **Guest threads initially run one at a time.** The threads of a process
   are tasks in our scheduler on a single Web Worker. This is simple,
   deterministic and works without `SharedArrayBuffer`. Parallel execution
   (one Worker per thread with shared memory) comes after the JIT if
   measurements show a benefit.
4. **Images use riscv64 Alpine (musl).** Run real packages as distributed.
   Switching to AArch64 or x86-64 is separate work. See the
   [open questions in the project vision](vision.md#open-questions).

## Workstreams

Each workstream has small deliverables (U = user mode, B = browser, N = Node,
P = performance, I = images). Sizes are **S** (days), **M** (1–2 weeks) and
**L** (weeks). They help order the work.

### U — Linux compatibility

| # | Deliverable | Enables | Size |
|---|---|---|---|
| U1 | ✅ Dynamic linking, minimal `/proc`, `sysinfo`, `sched_getaffinity` | Python and nearly every Alpine package | — |
| U2 | ✅ **On-demand memory (VMAs)**. `mmap` reserves address space and pages are allocated on first access. Per-page permissions (`PROT_NONE`, read-only, executable), working `mprotect`, `mremap`, `MAP_SHARED` file writeback, `madvise(DONTNEED)`, `/proc/self/maps` | Go and Java (which reserve GBs of address space), guard pages, programs that detect W^X | M |
| U3 | ✅ **Threads**. `clone` with `CLONE_VM`/`CLONE_THREAD`/`CLONE_SETTLS`/`CLONE_CHILD_CLEARTID`, address space shared across tasks, `futex` (wait/wake/requeue, bitset, timeout), `set_tid_address`, thread `exit`, `tgkill`, per-thread signals, and `exit_group` terminating every thread | Ruby, Go, Java, Rust, Python with `threading`, threaded OpenSSL/sqlite, `make -j` | L |
| U4 | ✅ **Event-driven I/O and timers**. `epoll`, `eventfd`, `timerfd`, `signalfd`, `select`/`pselect6`, `poll` for all fd types, `alarm`/`setitimer`/`timer_create`, and consistent `O_NONBLOCK` throughout | Event loops (asyncio, libuv, Go netpoller, Ruby, PHP-FPM), `timeout`, `watch` | M |
| U5 | ✅ **Full signal support**. Fault handlers (`SIGSEGV` with `si_addr` and `SEGV_MAPERR`/`SEGV_ACCERR`, `SIGILL`, `SIGTRAP`). A blocked or ignored fault terminates execution. Working `sigaltstack` with `SA_ONSTACK` handles stack overflow on the alternate stack. `siginfo` for `kill`/`tkill`/`sigqueue`/`SIGCHLD`/timers, queued real-time signals, and preemption of a looping thread with `SIGURG`. RISC-V division by zero does not raise `SIGFPE` | Go (nil pointers trigger a panic), the JVM, programs that handle faults | M |
| U6 | ✅ **Job control and PTYs**. Stop signals (`SIGSTOP`, `SIGTSTP`, `SIGTTIN`, `SIGTTOU`) stop every thread of a process until `SIGCONT`, which discards pending stops (and a stop discards a pending `SIGCONT`); parents see it through `SIGCHLD` (`CLD_STOPPED`, `CLD_CONTINUED`), `wait4` (`WUNTRACED`, `WCONTINUED`) and the new `waitid` (`WNOWAIT`). Ctrl-Z on a terminal stops the foreground group. Sessions own their controlling terminal (`setsid`, `TIOCSCTTY`, `TIOCNOTTY`, `/dev/tty`); background groups reading get `SIGTTIN` (`EIO` when ignored) and writing with `TOSTOP` or changing settings get `SIGTTOU`. A session leader's exit hangs up its terminal (`SIGHUP` and `SIGCONT` to the foreground group), and orphaned groups with stopped members get the same. `/dev/ptmx` and `/dev/pts/N` give pseudo-terminals (`posix_openpt`, `unlockpt`, `ptsname`, `ttyname`, window size with `SIGWINCH`, hang-ups on either side). **Measured.** `jobtest.c` produces identical output to qemu, with and without the JIT. Not yet tried: BusyBox `fg`/`bg`/`jobs`, `script`, `tmux`, `vim :terminal`; snapshots refuse an open pseudo-terminal | Full interactive shells and editors | M |
| U7 | ✅ **Local networking**. AF_UNIX `socket` (stream, dgram, `socketpair`, pathname and abstract addresses, fd passing with `SCM_RIGHTS`, `SO_PEERCRED`) and AF_INET/AF_INET6 over loopback (`bind` with ephemeral ports, `listen`/`accept4`/`connect`, `sendmsg`/`recvmsg`, socket options) inside the system. **Measured.** `socktest.c` produces identical output to qemu. Python starts an `http.server` in a thread and queries it with `urllib` at 127.0.0.1 (44 s, almost all spent importing HTTP modules). Pending work includes `SOCK_SEQPACKET` and enforcing the backlog | Servers and clients in the same sandbox, databases (sqlite already works, Postgres and Redis need this), web app tests | L |
| U8 | **External networking**. 🟡 Part 1 ✅ in the CLI. Nonblocking network calls in the `Host` trait (`tcp_connect`, `udp_open`, `net_send`, `net_recv`, `net_poll`, `net_shutdown`, `net_close`) and `HostNet` on top of `std::net`, using qemu's user-network addresses (guest 10.0.2.15, host 10.0.2.2, DNS 10.0.2.3 forwarded to the host resolver, with `/etc/resolv.conf` and `/etc/hosts` in every file system). **Measured.** `nettest.c` (blocking and nonblocking TCP, refusal with `SO_ERROR`, edge-triggered `epoll`, 1 MB echo with both directions saturated, UDP) produces identical output to qemu in tests and in the CLI (0.2 s). The CLI uses 0.08 s of CPU while waiting 2 s for the network. Over the public internet, CLI `busybox nslookup` and `busybox wget` for example.com take 0.06 s each. Alpine Python resolves names, downloads over HTTP and opens HTTPS with the guest's OpenSSL (including pypi.org) in 3.6 s, plus 31 s to start and import `ssl`. Part 2 ✅ locally. `WispNet` forwards the same calls over a WebSocket opened by the host using a [Wisp](https://github.com/MercuryWorkshop/wisp-protocol) proxy (v2 with open acknowledgments and UDP, plus OpenCPU's 0xF0 extension for half-closing). `proxy/` contains a server (a Cloudflare Worker using `connect()` and a Bun development server) with DNS over HTTPS and port and origin allowlists. External connections enter the guest through `Process::inbound_connect`. The CLI publishes ports (`-p 8080:8000`), and the playground opens guest servers in a tab (`port/8000/`, through a Service Worker that forwards HTTP to the guest worker). **Measured.** `nettest.c` over Wisp (with an in-test proxy) produces identical output to qemu. In the browser, `nslookup` and `wget` for example.com work through the Bun proxy, and a page served by the guest's `nc -l` opens in a tab. In the CLI, Alpine's `python3 -m http.server` published with `-p` answers the host's `curl` in 20–54 ms per request (ready after 45 s of Python startup). Remaining work includes deploying and validating the Cloudflare Worker (`connect()` cannot reach Cloudflare's own IPs, which may affect registries such as npm), streaming responses and WebSockets for guest servers (Vite HMR), and navigation to absolute paths outside the Service Worker's scope | `pip install`, `gem install`, `go get`, `cargo fetch`, opening a development app in a tab | L |
| U9 | ✅ **File system fidelity**. Credentials (`setuid`, `setreuid`, `setresuid`, `setfsuid`, the group calls, `setgroups`, set-user-ID programs) and permission checks as Linux makes them for a user and for root: search, read, write and execute bits, sticky directories, `chmod`/`chown`/`utimensat` rules, `access` with the real ids, set-group-ID directories, writes dropping the set-user-ID bit. Processes run as uid 1000 (`user`) by default; `/etc/passwd`, `/etc/group`, `/root` and `/home/user` come with every tree. `fcntl` record locks (POSIX and open file description, split, merged, waited for, released on close and exit), `inotify` (create, open, access, modify, attributes, close, moves with cookies, delete, one-shot watches), `statfs` per file system, `sendfile`, `copy_file_range`, `splice`, `tee`, `preadv`/`pwritev` and the `v2` calls. `/proc` has a directory per process (`stat`, `status`, `cmdline`, `comm`, `maps`, `statm`, `mounts`) and the system's `mounts`, `uptime`, `loadavg` and `stat`. **Measured.** `permtest.c` and `iotest.c` produce identical output to qemu; the BusyBox, Python and Ruby suites still pass with permissions enforced. Not yet: `IN_DELETE_SELF` waits for the last close; `/proc/PID/fd` and `environ` | Package managers (`apk`, `pip`, `npm` with locks), build tools, file watchers | M |
| U10 | ✅ **Resources and accounting**. CPU time per thread and process (the host's time running their slices) in `getrusage` (self, thread, children), `times`, `wait4`'s rusage and the CPU-time clocks, including `clock_getcpuclockid`. Resource limits (`getrlimit`, `setrlimit`, `prlimit64`, also on other processes) inherited and enforced: `RLIMIT_NOFILE` on every call that makes a descriptor, `RLIMIT_FSIZE` with `SIGXFSZ`, `RLIMIT_NPROC`, `RLIMIT_AS` on `mmap`/`brk`/`mremap`, `RLIMIT_STACK` for a new program's stack, `RLIMIT_CPU` with `SIGXCPU`. Nice values (`getpriority`/`setpriority`), scheduling policies, `prctl` (names, parent-death signal, child subreapers, dumpable, `no_new_privs`), `getcpu`, `sched_setaffinity`. **Measured.** `restest.c` produces identical output to qemu. System time is always 0 | `time`, benchmarks, programs that tune themselves | S |

### P — Performance

Performance is critical to the product because Python takes about 8 s just
to start.

| # | Deliverable | Expected gain | Size |
|---|---|---|---|
| P1 | ✅ Fast memory. A software TLB fronts a fast-hashed page table, loads and stores bypass the generic path, and the block cache uses fast hashing. **Measured.** Compute-only programs ran 6–21% faster, leaving the interpreter as the bottleneck. The Python test ran 2.4× faster (142 s → 60 s) by avoiding whole-file copies on every `mmap` | 1.5–2× in the interpreter | S |
| P2 | ✅ Block chaining and per-page translation caching, with fine-grained invalidation (`munmap`, `mprotect`, `mremap` per page, and `fence.i` limited to code pages that were written to). **Measured.** Interpreter performance stayed flat because operations dominate the cost. This work provides the foundation for the JIT | Fewer dispatches and a foundation for the JIT | M |
| P3 | ✅ IR optimizations (`opencpu-opt`). Register forwarding, constant propagation, dead register writes (preserving precise faults) and dead code. **Measured.** 1.3× faster in the interpreter (`cpu` 53→40 s, `fp` 14.3→11.2 s). The hash loop went from 39 to 26 operations | 1.5–3× | M |
| P4 | ✅ **Wasm JIT** (`opencpu-backend-wasm`). Blocks executed 50 times are compiled in batches, with one module per batch, registers in locals and tail calls between blocks. **Measured.** `cpu` 53→4.4 s (2.8× qemu's time), `sha256sum` 152×→7× qemu's time, `fp` 9× qemu's time. In the browser, `cpu` runs in 6.4 s. Next steps are inlining the TLB in generated code and compiling larger regions (traces) | 10–30× speedup, targeting 2–5× qemu's time | L |
| P5 | Cranelift for the native CLI | Parity with qemu outside the browser | M |
| P6 | ✅ **Snapshot and restore**. `Process::snapshot` saves the entire system (all processes and threads, memory including pages shared between processes, file system, descriptors, pipes, `epoll`/`eventfd`/`timerfd`/`signalfd`, signals, timers and terminal) in a custom format. `Process::restore` resumes it with monotonic clocks continuing where they left off. The translation cache and JIT code are rebuilt. `opencpu snapshot` runs the program in a virtual terminal with a clean environment until it asks for keyboard input. It first types any input supplied by `--type`, then saves the snapshot. `opencpu run --snapshot` and `GuestProcess.fromSnapshot` resume it. **Measured.** Alpine Python 3.14 with `json`, `ssl` and `sqlite3` imported produces a 53.8 MB snapshot (19 MB with gzip, 15 MB with zstd, compared with 13.6 MB for the gzip-compressed tar image alone). It restores in 42 ms in the CLI and 15–50 ms in the browser. From CLI launch to the first response, it takes 0.101 s, compared with 15.8 s from scratch and 2.7 s in qemu-riscv64 (27× faster than qemu, `bench/python.py`). On top of an image (B6), the snapshot records only changes and is 4.0 MB. Snapshots currently reject open sockets. Compiling hot blocks immediately on restore is still pending, so the first input at the REPL still goes through the interpreter | Python ready in milliseconds, avoiding 100 million startup instructions | M |
| P7 | ✅ Cross-process JIT. Blocks are keyed by address and code bytes, and all processes share execution counts and compiled code. When the number of compiled blocks exceeds 100,000, the JIT resets and releases memory. With `fallocate` and `flock`, `go build` completes. **Measured.** `go build` for a program with goroutines completes in **17.5 min** (previously it exceeded 2 GB and still had not completed after 1 h, compared with 1.3 GB now. qemu takes 1.5 min on 12 cores, or 5.4 min of CPU time). Twenty `gofmt` runs went from 3.8 s to 2.0 s | Build tools (`go build`, `make`, `gcc`) and shells that run many programs | M |

### B — Browser

| # | Deliverable | Size |
|---|---|---|
| B5 | ✅ `busybox sh` in the React terminal, using a downloaded tar image and a file system mounted in the worker, with Ctrl-C, resizing and timers | S |
| B6 | ✅ **On-demand images and persistent files**. The custom format (`opencpu image`, `Image`) has a header, a zstd-compressed index of the entire tree, and file contents in 256 KiB zstd-compressed chunks. Each image is identified by SHA-256. Mounting reads only the index. A file (`NodeKind::Stored`) is read through the new `Host::image_read` when a program opens, executes or maps it. The syscall waits for the chunk while the host keeps running. In the browser, range requests group adjacent chunks, which Cache Storage keeps by image ID. User changes form an overlay. `Fs::save_files` saves only changes from the image, and the playground writes them to OPFS. Files are available when the shell reloads, and a button clears them. Snapshots layered over an image reference its files by number, list upfront the files required to restore, and are compressed. **Measured.** The Python image is 12.3 MB (gzip tar is 13.5 MB, index is 12 KB). Python reads 7.4 MB before responding to the first line. A snapshot at the prompt is 4.0 MB (down from 53.8 MB). In the browser, the first visit downloads a 4 MB snapshot plus 6 MB of the image and restores in 0.4–0.5 s. Subsequent visits read from cache and open in about 0.3 s (decompressing the snapshot in Wasm takes 130 ms). The shell opens in 40 ms with the 0.66 MB image. In the CLI (`bench/python.py`), going from an image-backed snapshot to the first reply takes 0.223 s (qemu starting Python takes 2.78 s, and the previous 48.8 MB all-inclusive snapshot took 0.101 s, with decompression accounting for the difference). Remaining work includes on-demand pages for mapped files (restoration currently reads whole mapped libraries), native browser decompression, and incremental overlays (each save currently rewrites the entire tree, a few KB) | M |
| B7a | **SDK core** (`@opencpu/sdk`). Boot a machine in a Web Worker from an image and an optional snapshot (`OpenCPU.boot`). Run any number of commands over its life (`spawn`/`run`) with their own stdin, stdout and stderr streams, environment, working directory, exit status, `kill`, a wall-clock timeout and resource limits (U10). Read, write, list and watch files (`fs`, `inotify`). Save the machine (`snapshot`). Needs a host-side `Process::spawn` that adds a top-level process to a running system with host channels as its standard streams | M |
| B7b | **Terminals in the SDK**. Attach a terminal (xterm.js or any widget) to a shell on its own pseudo-terminal (U6), several at once on the same machine, with resizing and Ctrl-C/Ctrl-Z. Covers the multi-terminal part of B8 | S |
| B7c | **Ports and previews in the SDK**. A guest server's port as a URL the page can open in an `iframe`, through the Service Worker the playground uses, with streaming responses and WebSockets (the browser part of U8 part 2), so a preview reloads when files change | M |
| B7d | **Accounts**. A customer server creates a session token with its secret key, or a publishable key is bound to registered origins; the SDK selects the networking mode (`fetch()` bridge, Atlantic proxy or self-hosted proxy). See [Networking and accounts](vision.md#networking-and-accounts-decided-on-2026-12-05). Publishing the package to npm happens when the API settles | S |
| B8 | Multiple tabs or terminals on the same machine, and a file editor connected to the file system | S |
| B9 | **Network bridge over `fetch()`** (free browser networking without a proxy). Synthetic DNS records the hostname, TLS terminates in Wasm with a per-session CA installed in the image, and HTTP requests are reissued through `fetch()`. Supports HTTP(S) endpoints with CORS. Completion criterion is to run `pip install requests`, `apk add` and `npm install` in the browser without a proxy, and measure which operations succeed | M |
| B10 | Proxy authentication with Ed25519 session tokens in the WebSocket subprotocol, per-account quotas and metering, and support for a customer token issuer in the self-hosted proxy | S |

### E — Product examples

Three applications built only on the SDK, in `examples/`, each a small
product a customer could ship. They decide what the SDK must offer, and
each comes with an automated test in a headless browser.

| # | Example | Needs | Completion criterion |
|---|---|---|---|
| E1 | **Code judge** (a LeetCode-like platform). A list of problems, an editor, and the user's solution run against hidden test cases on the user's own machine, with verdicts (accepted, wrong answer, time limit, runtime error, memory limit) and per-case times. Languages: Python, C (`tcc`) and Ruby, from warm snapshots | B7a, U10 | Solve three problems in each language; a wrong, a slow and a crashing solution each get the right verdict; the first run starts in under a second on a second visit |
| E2 | **Git and Linux course**. Lessons with a real terminal (Alpine `git`, `bash`, `sqlite3`) and exercises checked automatically by commands the page runs on the same machine (branch exists, commit contains a file, merge done). Progress and files survive a reload | B7a, B7b | Complete the course's lessons in the browser, with each check passing only when the exercise is done |
| E3 | **Site generator** (a Lovable-like builder). A chat with a mocked AI that streams files into the machine, a build or a static server running there, and a live preview in an `iframe` that reloads as files change. Static HTML, CSS and JavaScript first; Vite and React once Node runs (N1–N4) | B7a, B7c, then N1–N4 | Three prompts produce three different sites whose previews load; editing a file updates the preview without a full rebuild |

### N — Node.js on V8

| # | Deliverable | Size |
|---|---|---|
| N1 | JS runtime with modules (`require`/ESM), `process`, `fs` (synchronous and asynchronous) and `path` on top of the `opencpu-user` file system | M |
| N2 | `child_process` connected to the process table (Node calls `sh` or `python3`, and emulated `sh` calls `node`), with stdio over shared pipes | M |
| N3 | `net`/`http` over U7 sockets, with ports exposed by U8 | M |
| N4 | `npm install` (registry access through the U8 proxy), `npx`, Vite and Next in dev mode | L |

### I — Images and languages

Each image is an Alpine riscv64 rootfs with the language and its tools, frozen
after warm-up (P6). The completion criteria become automated tests that
compare results with qemu.

| Language | How it runs | Dependencies | Completion criterion |
|---|---|---|---|
| Shell, coreutils, Lua, Perl, SQLite, jq | Alpine binaries | U1 ✅ | Real scripts and the BusyBox test suite |
| **Python** | Alpine CPython | U1 ✅, U4, U9, plus U8 for `pip install` and U3 for `threading` | REPL, `pip install` for a pure Python package and a native wheel (`numpy`), a subset of the CPython test suite |
| **C/C++** | `tcc` (fast) and Alpine `gcc`/`clang` | U1 ✅, U2 (`cc1` and `clang` use a lot of memory) | Compile and run a project with `make`, with `clang` after the JIT |
| **PHP** | Alpine `php-cli` | U1 ✅, U4, plus U7/U8 for `php -S` | `composer install` and an app served in the browser |
| **Ruby** | Alpine MRI | U3 (creates threads), U4 | `irb`, `bundle install`, `rails new` in the lightweight model |
| **Go** | Alpine Go toolchain | U2, U3, U4, U5 | `go run`, `go build` and `go test` for a module, and an exposed HTTP server |
| **Rust** | Alpine `rustc`/`cargo` | U2, U3, U9, P4 (LLVM is too expensive to interpret) | `cargo build` for a small project with local dependencies |
| **Java** | OpenJDK in `-Xint` mode | U2, U3, U5, P4 | `javac` + `java` for an offline Maven project |
| **Node.js** | Browser V8 (N1–N4) | U7, U8 for networking | `npm install` + `npm run dev` with Vite, as in WebContainers |

## Proposed order

Product first (reordered on 2026-12-06): the SDK and three examples built
on it come before Node, more speed and system mode, so that the product
can be shown and tried early. What the examples miss decides what comes
next. The [roadmap to beta 1.0](beta-roadmap.md) turns this order into
phases (F1–F15).

```mermaid
flowchart LR
    U[U1–U10 ✅ Linux compatibility] --> B7a[B7a SDK core]
    P[P1–P4, P6, P7 ✅ speed and snapshots] --> B7a
    B6[B6 ✅ images] --> B7a
    B7a --> E1[E1 code judge]
    B7a --> B7b[B7b terminals] --> E2[E2 Git course]
    B7a --> B7c[B7c ports and previews] --> E3[E3 site generator]
    E3 --> N1[N1–N4 Node on V8] --> E3v[E3 with Vite]
    B7a --> B7d[B7d accounts] --> B10[B10 proxy tokens]
    U8[U8 part 2 deploy] --> B7d
```

Each milestone has a demonstration.

1. ✅ **Milestone 1 — Python and a shell in the browser.** B5, P1, U9.
2. ✅ **Milestone 2 — Languages with threads.** U2, U3, U4, U5. Ruby and Go
   produce identical output to qemu (a Go program with goroutines takes
   11 s with the JIT and 164 s in the interpreter).
3. **Milestone 3 — SDK.** B7a. A page boots a machine, writes files, runs
   commands with their output and status, and saves it, in a few lines of
   JavaScript.
4. **Milestone 4 — Three products.** E1 (with B7a), E2 (B7b) and E3 (B7c),
   in that order: the judge needs only the core, the course adds
   terminals, the site generator adds previews.
5. **Milestone 5 — Node and accounts.** N1–N4 (E3 moves to Vite and
   React), B7d, B10, and U8 part 2 deployed: the SDK ships to customers.
6. **Milestone 6 — Speed.** Python starting in under 1 s without a
   snapshot and times 2–5× qemu's in the browser (today about 7× at the
   median); P5 for the CLI; B8 and B9.
7. **System mode** (`opencpu-system`) after that, reusing the SDK, Node
   and the network.

JIT work can start in parallel at any point after P1. It is independent of
the U workstream, whose tests run more slowly without it.

## Validation

- **Compare against real Linux.** Run the same binary under qemu-riscv64
  for each new test and compare stdout, stderr and exit status, as in
  `tests/run.rs`, `tests/busybox.rs` and `tests/python.rs`.
- **Run growing subsets of external suites.** Include `libc-test` (musl),
  LTP syscall tests, the BusyBox and CPython test suites, and `go test`
  for the Go standard library.
- **Benchmark each performance milestone.** Update the comparison against
  native execution and qemu in `bench/`.
- **Keep large packages outside the repository.** Download packages such
  as BusyBox and Python with scripts (`tests/*/fetch.sh`) and enable them
  through environment variables, for licensing and size reasons.

## Specific risks

| Risk | Mitigation |
|---|---|
| Wasm32 memory (4 GiB total) | U2 (allocate pages on use), lean images, and Memory64 when browser support stabilizes |
| Sequential guest threads make Go and Java slow | Acceptable for playgrounds. Add Workers with shared memory after the JIT |
| Browser networking depends on a proxy due to the lack of direct sockets | A product-managed proxy and package caching (PyPI, npm) |
| Languages with their own JIT (JVM) inside the emulator | Use `-Xint` for compatibility and evaluate alternatives for each language |
| Large scope | One milestone at a time, each with a demonstration and tests |
