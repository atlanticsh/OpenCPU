# Roadmap: epics, stories and tasks

The work breakdown of the [roadmap to beta 1.0](beta-roadmap.md). That
document is the plan: its fifteen phases (F1–F15) are the **milestones**,
with their order, dependencies and exit criteria. This document breaks
each milestone into the work that delivers it, keeps the record of what
is already done with its measured results, and holds the backlog of what
comes after the beta.

> **Since 2026-12-09** the browser runtime (the WebAssembly bindings that
> were `opencpu-wasm`), the image recipes (`images/`), the network gateway
> (`proxy/`), the playground (`examples/hello`) and the benchmarks
> (`bench/`) are Atlantic's, in the private repository `atlanticsh/runtime`;
> the SDK downloads the runtime from Atlantic's servers, as WebContainers'
> does, under terms in the style of Docker's (free for individuals,
> education, open source and small businesses). Milestones below that
> name those parts are carried out there; paths to them in this document
> point to that repository.

Keep the **architecture general and deliver working features end to end**.
Every user-mode change ends with a real program working and a test that
compares its output with real Linux under qemu-riscv64.

## How to read this document

| Level | ID | What it is | Done when |
|---|---|---|---|
| **Milestone** | `F1` | A phase of the beta roadmap | its exit criteria in the beta roadmap hold |
| **Epic** | `F1-E1` | A large body of work inside a milestone, sized **S** (days), **M** (1–2 weeks) or **L** (weeks) | all its stories are accepted |
| **Story** | `F1-E1-S1` | A capability, from the point of view of who uses it, with an acceptance criterion | its acceptance criterion passes as an automated test |
| **Task** | `F1-E1-S1-T1` | A piece of engineering that delivers part of a story | its code, tests and documentation are merged |
| **Subtask** | `- [ ]` | A step of a task, a checklist item | checked |

Status: ✅ done, 🟡 partly done, ⬜ not started. Tags in parentheses are
the identifiers used before this breakdown (U8, B7a, N1…) and the SDK's
runtime requirements (R1–R16, in `opencpu-sdk/documentation/node/
architecture/runtime-requirements.md`). Every task follows the
repository's rules (`AGENTS.md`): tests, changelog entries, documentation
in step.

When a story is accepted, mark it ✅ and write its measured results next to
it; when a milestone's epics are all done, mark the milestone in the beta
roadmap.

## Current state (2026-12-07)

| Area | State |
|---|---|
| CPU | Full RV64GC (I, M, A, F, D, C, Zicsr, Zifencei). The decoder was checked against `llvm-mc` and the official riscv-tests pass |
| Execution | IR interpreter with an optimizer and a **Wasm JIT** that turns hot blocks into WebAssembly modules (wasmtime in the CLI, the browser's engine on the web), shared by every process. Integer code takes 2.8× qemu's time in the CLI; in the browser the JIT takes 2.6–21× qemu's native time (median about 7×) |
| Snapshots | Save and restore the whole system (`opencpu snapshot`, `run --snapshot`, `GuestProcess.fromSnapshot`), over on-demand images. Python from a snapshot answers in 257 ms in the browser |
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
| Browser | The playground (`examples/hello`): BusyBox shell and Python in a worker, OPFS persistence, guest servers in a tab |
| Machines (F1) | A system booted without a program (`Process::boot`, `GuestMachine`): the host starts programs as any user with limits, talks to them through pipes or a pseudo-terminal, gets exit reports, reads and changes files as a user, watches them, follows every program's start and end and what the machine waits on, and snapshots it between commands |
| Product | The Node SDK (`opencpu-sdk`): phases 0–2 implemented and tested in Node, Chromium and Firefox; Python answers through a zygote in under 1 s. The registry live at `registry.atlantic.sh/opencpu` with four images built from recipes (`images/`: `alpine`, `python`, `judge`, `git`) and published there with their sources; the playground loads its shell and Python from it. Accounts (`id.atlantic.sh`) decided, not built |

## Decisions that shape the work

1. **Node.js runs directly in the browser's V8.** Emulating the `node`
   binary would put a JIT engine inside an interpreter, the worst case for
   performance. A JS layer implements the Node APIs (`fs`, `child_process`,
   `process`, `net`) on top of the **same** file system and process table
   as `opencpu-user`. An emulated `sh` that runs `node` enters that layer,
   while `child_process.spawn("python3")` enters the emulator. Native
   addons (`.node`) require Wasm versions, as in WebContainers.
2. **The same rule applies to other languages with their own JIT** (Java,
   .NET). Interpreted mode (`-Xint`) can provide compatibility, while
   practical performance requires our JIT or a browser-native alternative.
3. **Guest threads run one at a time.** The threads of a process are
   tasks in our scheduler on a single Web Worker: simple, deterministic,
   no `SharedArrayBuffer`. Parallel execution comes later if measurements
   show a benefit.
4. **Images use riscv64 Alpine (musl).** Real packages as distributed.
   Other architectures are separate work (see the
   [open questions in the project vision](vision.md#open-questions)).
5. **Product first** (2026-12-06): the SDK and three example products
   come before more speed and system mode; what they miss decides what
   comes next.

---

## Milestones of beta 1.0

### F1 — Runtime for the SDK ✅

Repository: OpenCPU (`opencpu-user`, `opencpu-wasm`). Exit criteria:
[beta roadmap F1](beta-roadmap.md#f1--runtime-for-the-sdk-opencpu--l).

#### F1-E1 · Machines without a first program — M · ✅ (R1, R14)

**F1-E1-S1 · Boot a machine that lives until it is destroyed.** As the
SDK, I boot a machine from an image or a snapshot with no program, and it
keeps running (and reaping orphans) until I end it.
✅ `tests/machine.rs`: `an_idle_machine_is_blocked`,
`init_adopts_and_reaps_orphans` (with the JIT too), `proc_lists_init`.

- **F1-E1-S1-T1 · Init.** A pid-1 process without threads that never runs.
  - [x] Add init to the process table (`ppid` 0); top-level processes have `ppid` 1
  - [x] Reparent orphans to init (or the nearest subreaper) instead of the first program
  - [x] Reap init's zombie children after each slice, recording their exits for F1-E3
  - [x] Never set `system_exit` in machine mode; `step` reports `Blocked` when nothing can run
  - [x] Tests: orphan adoption and reaping; `/proc` lists init
- **F1-E1-S1-T2 · `Process::boot(fs, BootOptions)`.**
  - [x] `BootOptions`: default uid/gid, cwd, environment, limits
  - [x] Make `/workspace` (0755, default user) and the default user's home when missing (R14)
  - [x] Machine mode in snapshots: init and the mode saved; snapshot format version bumped
  - [x] Keep `Process::load` working for the CLI and the playground

**F1-E1-S2 · Start programs in a running machine.** As the SDK, I start
any number of top-level programs, each in its own session, as a given
user with given limits.
✅ `spawns_programs_one_after_another`, `spawn_errors_are_execves`,
`programs_run_as_the_requested_user`, `root_writes_etc_and_users_cannot`.

- **F1-E1-S2-T1 · `Process::spawn(host, &SpawnSpec)`.**
  - [x] Share `load_image` and the `#!` handling with `execve`
  - [x] Resolve `argv[0]` in `PATH`, `cwd` as the spawned user (ENOENT, EACCES, ENOTDIR fail the spawn)
  - [x] New session and process group per spawn; process name (`comm`) and `cmdline` set
  - [x] Image files still on their way: return `PENDING` and retry
- **F1-E1-S2-T2 · Credentials, limits and environment (R4).**
  - [x] `Cred::user(uid, gid)` and root (all ids 0) from the spec
  - [x] Limits as given; for `RLIMIT_CPU`, hard = soft + 1 s
  - [x] `HOME`, `USER`, `LOGNAME` from the machine's `/etc/passwd` unless given
  - [x] Tests: limits visible through `restest`-style checks; root can write `/etc`, `user` cannot

#### F1-E2 · Host channels — M · ✅ (R2)

**F1-E2-S1 · Talk to a process through its standard streams.** As the
SDK, I write a process's stdin and read its stdout and stderr, with the
semantics of pipes.
✅ `a_blocked_writer_continues_after_the_host_reads` (128 KiB through a
64 KiB pipe), `init_adopts_and_reaps_orphans` (the child writes to the
channel it inherited), `a_closed_output_gives_sigpipe`, with the JIT
too; `cat` in the BusyBox suite (`machine_cat_echoes_its_input`, run
with `OPENCPU_BUSYBOX`).

- **F1-E2-S1-T1 · Channel table.**
  - [x] Three pipes per `Stdio::Pipes` spawn; the guest's descriptors 0–2 are ordinary pipe ends
  - [x] Host ends kept by `ChannelId`, returned with the pid
  - [x] `channel_write` (bytes accepted, 0 when full), `channel_read(max)`, `channel_close`, `channels_ready`
- **F1-E2-S1-T2 · Semantics and tests.**
  - [x] Blocked readers and writers woken by host calls
  - [x] End of file and `SIGPIPE` when the host closes its ends
  - [x] `poll`/`epoll` on channel pipes unchanged
  - [x] Tests listed in the story, with and without the JIT

#### F1-E3 · Exit reports and signals from the host — S · ✅ (R5, R6)

**F1-E3-S1 · Know how each process ended.** As the SDK, I learn each
process's status, CPU time, peak memory, and which limit stopped it.
✅ `reports_the_cpu_limit`, `reports_the_file_size_limit`,
`reports_the_memory_limit`, `signals_from_the_host`,
`kill_ends_a_waiting_program`.

- **F1-E3-S1-T1 · `ExitReport` and `take_exits`.**
  - [x] Status, CPU time (with reaped children), peak resident size
  - [x] Record `RLIMIT_AS` refusals in the task (`mmap`, `brk`, `mremap`)
  - [x] Classify the limit from the signal and the record
- **F1-E3-S1-T2 · `Process::kill(pid, sig)`.**
  - [x] `SI_KERNEL` signals to host-started processes; `ESRCH` for reaped pids
  - [x] Tests: `SIGTERM`, `SIGKILL`, stop and continue

#### F1-E4 · Host file API — M · ✅ (R7)

**F1-E4-S1 · Read and write the machine's files without a process.** As
the SDK, I read, write, list, stat, remove, rename and chmod files acting
as a user, with Linux's errors.
✅ `host_file_operations`, `reads_wait_for_image_pieces`,
`guest_watchers_see_host_changes` (`IN_CREATE`, `IN_MODIFY`,
`IN_CLOSE_WRITE` for a host write). The API takes the acting user as a
`Who` (`Who::user(uid, gid)`, `Who::root()`).

- **F1-E4-S1-T1 · `fs_*` methods.**
  - [x] Reuse `files.rs` internals with `Fs::who` set to the acting user
  - [x] Image reads through the host (`PENDING` while pieces arrive)
  - [x] Errnos returned unchanged; `write` with parents, mode, append
- **F1-E4-S1-T2 · Notifications.**
  - [x] Emit `inotify` events for every host change
  - [x] Tests listed in the story

#### F1-E5 · Host terminals — S · ✅ (R3)

**F1-E5-S1 · Run a program on a terminal the host holds.** As the SDK, I
start a shell on a pseudo-terminal whose master I hold.
✅ `a_terminal_runs_an_interactive_program`, `ctrl_c_on_a_terminal_interrupts`
(and a closed terminal hangs up with `SIGHUP`), `a_resize_reaches_the_program`
(`TIOCGWINSZ` and a pending `SIGWINCH`), with the JIT too; `sh`,
`sleep` and `stty size` in the BusyBox suite (`machine_shell_on_a_terminal`).

- **F1-E5-S1-T1 · `Stdio::Terminal`.**
  - [x] A pty whose master `End` the host table holds
  - [x] `setsid` and `TIOCSCTTY` on the slave before the program starts
  - [x] `channel_write` types keys (`Pty::type_keys`), `channel_read` takes output, `channel_resize` sets the size and sends `SIGWINCH`
  - [x] Tests listed in the story

#### F1-E6 · Reports for watches and event streams — M · ✅ (R8, R15, R16)

**F1-E6-S1 · Watch files from the host (R8).** *Accepted when* host
watches get events for host and guest changes, relative to the watched
path, following new directories when recursive. ✅
`host_watches_see_host_and_guest_changes`: directories made or moved in
are followed at once (what a moved-in one holds is reported as
created); host watches survive snapshots.
- **F1-E6-S1-T1 · Host watches** on the `inotify` instances.
  - [x] `host_watch(path, recursive)`, `host_unwatch`, `take_fs_events`
  - [x] Recursive: add watches as directories are created
  - [x] Tests: page write, guest `git commit`-like sequences, removal of the watched directory

**F1-E6-S2 · Report every program's start and end (R15).** *Accepted
when* `sh -c 'ls; echo x'` reports `Exec` for `sh` and `ls` (with
`ppid`) and their `Exit`s, and nothing is reported while reports are off.
✅ `reports_programs_starting_and_ending` (`proctest`'s `execve` of
itself, every exit), and `machine_reports_what_a_shell_runs` in the
BusyBox suite.
- **F1-E6-S2-T1 · `ProcEvent` reports.**
  - [x] `Exec` after a successful `execve` or a host spawn (argv, cwd, uid, tty)
  - [x] `Exit` with status and CPU time
  - [x] `set_proc_events`, `take_proc_events`; off by default

**F1-E6-S3 · Say what the machine waits on (R16).** *Accepted when* a
cold Python start reports `Waiting { on: Image { path } }` with its
library paths, then `Running`, then `Idle`, and `take_image_loads` lists
the files with their sizes. ✅ `reads_wait_for_image_pieces` (a program
waiting for a file of the image, the files listed with sizes and
readers) and `activity_follows_the_machine`; Python itself in F14.
- **F1-E6-S3-T1 · Wait reasons.**
  - [x] Record the reason where threads block (image `PENDING`, pipe or terminal read, sockets in `poll`, sleeps and timers, `wait4`)
  - [x] `activity()` with the first reason in order of interest
- **F1-E6-S3-T2 · Image loads.**
  - [x] Path of an image entry from the index; record entry, bytes and pid when read in
  - [x] `take_image_loads`

#### F1-E7 · Snapshots of machines — S · ✅ (R9)

**F1-E7-S1 · Save and restore a machine between commands.** *Accepted
when* a machine with files and a background process restores with both,
and a machine with an open host channel or pty is refused. ✅
`snapshots_keep_files_and_background_programs`, `snapshots_refuse_terminals`.
- **F1-E7-S1-T1 · Snapshot rules.**
  - [x] Save init, machine mode and the channel table
  - [x] Refuse open host channels and ptys (`Unsupported`)
  - [x] Tests listed in the story

#### F1-E8 · `GuestMachine` binding — M · ✅ (R13)

**F1-E8-S1 · Drive a machine from JavaScript.** As the SDK's worker, I
use every capability above through one Wasm class.
*Accepted when* a Node script loading the Wasm module boots a machine,
spawns, reads output and exit reports, uses the file API, a terminal,
watches and the reports, and snapshots it; the `wasm32` build stays clean.
✅ `crates/opencpu-wasm/tests/machine.mjs` (7 checks).
- **F1-E8-S1-T1 · The class.**
  - [x] Methods as listed in R13, errors thrown as `{ errno }`
  - [x] Keep `GuestProcess` for the playground
- **F1-E8-S1-T2 · Tests.**
  - [x] The Node script of the story: `crates/opencpu-wasm/tests/run-node.sh` builds for `wasm32` and runs it (7 checks pass)
  - [ ] Run it in CI (the repository has no CI yet)

#### F1-E9 · Release — S · ✅

- **F1-E9-S1-T1 · Release `opencpu-user` 0.9 and `opencpu-wasm` 0.6.**
  - [x] Changelogs, versions, the root changelog's crate table, tag (`v0.9.0`, 2026-12-07)
  - [x] This document and the beta roadmap marked with measured results

### F2 — Image pipeline and first images ✅

Repositories: OpenCPU (build), registry (publish). Exit criteria:
[beta roadmap F2](beta-roadmap.md#f2--image-pipeline-and-first-images-opencpu--registry--m).

#### F2-E1 · Image recipes and builds — M · ✅

**F2-E1-S1 · Build an image from a recipe with one command.** ✅ As a
maintainer, I describe an image (Alpine packages, extra files, the warm
snapshot's command) and one command produces everything the registry
serves.
*Accepted when* `images/build.sh python` produces `image.img`,
`warm.snap`, `manifest.json` and `sources.json` that the SDK's registry
client accepts. *Done*: Bun + TypeScript in `images/` (`bun test`, 12
tests); the manifest follows the SDK's contract (`images.md`, now with
snapshot format 4 and the `sources.json` format). A rebuild with the
same packages gives the same image id.

- **F2-E1-S1-T1 · Recipe format** (`images/<name>/recipe.toml`).
  - [x] Alpine release, packages, extra files, environment, user, warm command (plus smoke tests and a `prepare` script)
  - [x] Version scheme: `<upstream version>-r<n>`
- **F2-E1-S1-T2 · Build script.**
  - [x] Resolve dependencies from Alpine's `APKINDEX` (signature checked against Alpine's key; each package's control checksum and data hash checked)
  - [x] Unpack packages; add `/etc/passwd`, `/etc/group`, `/workspace`, `/home/user` (plus apk's database, so `apk` works, and BusyBox's applet links)
  - [x] `opencpu image`; `opencpu snapshot` for interpreters; `manifest.json` with digests and sizes
- **F2-E1-S1-T3 · Sources.**
  - [x] License of every package (`APKINDEX`'s `L:`), its aports commit and upstream source URLs
  - [x] Download and mirror the source archives (checked against the APKBUILDs' SHA-512; APKBUILDs are read, never run); `sources.json`

**F2-E1-S2 · The first four images.** ✅ *Accepted when* each boots in the
CLI from its files and runs its smoke command. Alpine v3.25; sizes as
published (compressed image, warm snapshot, sources):

| Image | Version | Packages | Image | Warm | Sources | Build (cached) |
|---|---|---|---|---|---|---|
| `alpine` | 3.25.0-r0 | 16 | 3.2 MB | — | 59.5 MB | 3.5 s |
| `python` | 3.14.10-r0 | 32 | 17.3 MB | 3.0 MB | 215.6 MB | 41 s |
| `judge` | 1-r0 | 44 | 26.7 MB | — | 243.8 MB | 60 s |
| `git` | 2.56.1-r0 | 38 | 20.6 MB | — | 145 MB | 25 s |

- [x] **F2-E1-S2-T1 · `alpine`** (BusyBox, apk): smoke `sh -c 'echo ok'`, `apk info`
- [x] **F2-E1-S2-T2 · `python`** (3.14, warm at the prompt): smoke `python3 -c 'print(2+2)'`
- [x] **F2-E1-S2-T3 · `judge`** (Python, `tcc`, Ruby): smoke a C, a Python and a Ruby hello
- [x] **F2-E1-S2-T4 · `git`** (git, bash, less, vi, sqlite3, a prepared repository at `/usr/share/opencpu/example.git`): smoke `git log`

#### F2-E2 · Publishing — S · ✅

**F2-E2-S1 · Publish a version safely.** ✅ *Accepted when* a publish
uploads a version, verifies every digest, updates `v1/index.json` last,
and refuses to overwrite a published version.
- **F2-E2-S1-T1 · Publish script** (registry repository). ✅ Checked
  against `cf dev`'s local bucket: the four published, a second publish
  refused.
  - [x] Upload files and sources (sources content-addressed, shared between images); verify each by size and SHA-256 through the registry
  - [x] Update `index.json` last; refuse existing versions
- **F2-E2-S1-T2 · Publish the four images**; check `/health` and a browser boot.
  - [x] Locally (`cf dev`)
  - [x] Production (2026-12-07): the four at `registry.atlantic.sh/opencpu`, `/health` ok, sources served (about 600 MB, shared between images)

#### F2-E3 · The playground on the registry — S · ✅

**F2-E3-S1 · The playground loads images from the registry.** ✅ *Accepted
when* `examples/hello` boots its shell and Python from
`registry.atlantic.sh/opencpu` with nothing in `public/`.
- [x] The playground resolves `alpine` and `python` from the registry (`VITE_OPENCPU_REGISTRY`) and writes its own commands at boot (`GuestProcess.writeFile`); against the local registry the shell starts in 245 ms (1.2 MB of the image fetched) and Python from its warm snapshot in 541 ms (6.1 MB)
- [x] Against `registry.atlantic.sh` with an empty browser cache: the shell starts in 1.4 s and Python from its warm snapshot in 3.6 s (6.1 MB fetched)

### F3 — SDK core 🟡

Repository: opencpu-sdk (`node/`). SDK implementation plan phases 0–2.
Measured on an AMD Ryzen 5 1600 (12 threads), against a local registry
(`cf dev`) with the `-r1` images.

#### F3-E1 · Package skeleton — S · ✅ (SDK phase 0)

**F3-E1-S1 · A typed, buildable package.** ✅ *Accepted when* the snippets
of every API page type-check against the declarations and CI builds,
lints and tests.
- **F3-E1-S1-T1 · Tooling.**
  - [x] `package.json` (exports `.`, `./server`, `./events`, `./sw.js`), TypeScript, tsup, Biome, Vitest (browser mode on Playwright), CI (`.github/workflows/ci.yml`)
- **F3-E1-S1-T2 · Declarations.**
  - [x] `types.ts` from `api/types.md`; `scripts/check-snippets.mjs` type-checks the 57 snippets of the user-facing pages (six documentation bugs fixed)
- **F3-E1-S1-T3 · Errors and the key guard.**
  - [x] `OpenCPUError`, errno mapping; `SECRET_KEY_IN_BROWSER` with no request made; `capabilities()`

#### F3-E2 · Worker and protocol — M · ✅ (B7a)

**F3-E2-S1 · A machine runs in its own worker.** ✅ *Accepted when* the
client boots a worker, gets `hello` with the protocol version, spawns,
receives output with credit-based backpressure and exits, and
`destroy` ends the worker.
- [x] **F3-E2-S1-T1 · Worker run loop** (from the playground's `worker.ts`): slices, message handling between them, waits on messages, image pieces and `waitMs`.
- [x] **F3-E2-S1-T2 · Protocol** (`protocol.ts`, `rpc.ts`): ids, responses, events, transfers, credit.
- [x] **F3-E2-S1-T3 · Image reader** in the worker: ranges aligned to 256 KiB blocks, each checked against `image.sha256s` when fetched and when read from the cache.

#### F3-E3 · Machines and processes — M · ✅ (B7a)

**F3-E3-S1 · Run commands and get results.** ✅ As an application, I create
a machine, `exec` commands with stdin, limits and timeouts, and get
`ExecutionResult`s.
*Accepted when* the SDK's phase-1 tests pass in Chromium, Firefox, WebKit
and Node (exit codes, signals, `SIGXCPU` as `resource-limit`, timeouts,
output limits, fork bombs, `COMMAND_NOT_FOUND`, `destroy` during `exec`,
isolation between machines). *Done in Node, Chromium and Firefox; WebKit
runs in CI.*
- [x] **F3-E3-S1-T1 · `Computer`, `create`, `destroy`, lifecycle and `state` events.**
- [x] **F3-E3-S1-T2 · `exec` and `run`**: result and reason mapping, `timeout`, `maxOutputBytes`, `AbortSignal`, limits.
- [x] **F3-E3-S1-T3 · `spawn` with pipes**: `ProcessHandle` callbacks and streams, `write`, `closeInput`, `kill`, `wait`.

#### F3-E4 · Registry client — S · ✅

**F3-E4-S1 · Boot by image name.** ✅ *Accepted when* `python`,
`python:3.14` and `python@sha256:…` resolve, an incompatible image is
refused, warm snapshots are used, and a corrupted piece fails with
`IMAGE_INTEGRITY_FAILED`.
- [x] **F3-E4-S1-T1 · Resolution and manifests.**
- [x] **F3-E4-S1-T2 · Caches** (Cache Storage, directory) and integrity checks (`image.sha256s`, added to every image by `images/build.sh`).

#### F3-E5 · Files and persistence — M · ✅

**F3-E5-S1 · Work with the machine's files.** ✅ *Accepted when* the SDK's
phase-2 tests pass (every `fs` method and error, `files` validation,
permissions as `user`, page and program seeing each other's writes).
- [x] **F3-E5-S1-T1 · `machine.fs` and `files`.**

**F3-E5-S2 · Keep files between visits.** ✅ *Accepted when* a persisted
machine finds its files after a reload, in a browser and on Node.
- [x] **F3-E5-S2-T1 · `persist`** (OPFS through sync access handles in the worker; a directory on servers) and `computer.persisted`.

#### F3-E6 · Host adapters — M · ✅

**F3-E6-S1 · The same API in a page and on a server.** ✅ *Accepted when*
every test above passes in both.
- [x] **F3-E6-S1-T1 · Browser adapter** (Worker, Cache Storage, OPFS).
- [x] **F3-E6-S1-T2 · Node adapter** (`worker_threads`, cache directory, persistence directory).

#### F3-E7 · Measurement — S · ✅

**F3-E7-S1 · A fast first answer.** ✅ *Accepted when* `computer.run` of
`print(2+2)` answers in under 1 s on a warm cache, measured and recorded
here with the browser and hardware. **Measured** (create, run, destroy;
best of three after a first run warmed the caches): **Chromium 470 ms,
Firefox 730 ms, Node 490 ms**. A fresh Python takes about 3.8 s in the
browser; the zygote (F3-E8) makes the difference.

#### F3-E8 · A Python zygote — M · ✅

**F3-E8-S1 · Interpreters answer without starting over.** ✅ *Accepted
when* a `python3` command forked from a started Python behaves as a fresh
one (`-c`, scripts, `-m`, stdin, exit codes, tracebacks, its own random
numbers) and answers in under 1 s.
- [x] **F3-E8-S1-T1 · Host fork of a waiting process** (`Process::spawn_fork`, `GuestMachine.spawnFork`): the child gets new channels and the request on the descriptor its parent waits on; tested in Rust (with the JIT) and from Node.
- [x] **F3-E8-S1-T2 · `zygote.py` and `zygote.snap`** in the `python` image (a machine snapshot, built and checked by `images/src/warm.mjs`); a child ends without the interpreter's teardown (exit handlers and flushed streams kept), 150–220 ms per command in Node instead of about 800 ms.
- [x] **F3-E8-S1-T3 · Routing** in the SDK: `exec` and `run` of `python3` as the default user fork the zygote; other users and options run the real `python3`.

#### F3-E9 · Release — S · ⬜

- [x] Publish the `-r1` images to `registry.atlantic.sh` (2026-12-07): the SDK's tests pass against it (32 in Node, 29 in Chromium; `print(2+2)` in 490–610 ms), and the playground runs from them
- [ ] Release opencpu-user 0.10 and opencpu-wasm 0.7 (spawn_fork), and `opencpu` 0.1 on npm
- [ ] WebKit in CI

### F4 — E1 code judge ⬜

Repository: OpenCPU (`examples/judge`).

#### F4-E1 · The application — M · ⬜ (E1)

**F4-E1-S1 · Browse and read problems.** *Accepted when* the list and a
problem page render from data files (statement, examples, hidden cases).
- **F4-E1-S1-T1 · Problems as data** and three problems with cases.
- **F4-E1-S1-T2 · Pages**: list, statement, editor (CodeMirror), language selector.

**F4-E1-S2 · Run and submit solutions.** *Accepted when* *Run* shows the
examples' outputs and *Submit* a verdict and CPU time per case.
- **F4-E1-S2-T1 · Judging**: a clean machine per submission from a snapshot; compile step with `tcc`; per-case limits; the verdict function; stop at the first failure.
- **F4-E1-S2-T2 · Results table.**

#### F4-E2 · Tests and demo — S · ⬜

**F4-E2-S1 · The judge is right and the page stays responsive.**
*Accepted when* the Playwright scenarios pass: three problems in each
language; wrong, slow, crashing and fork-bomb solutions get the right
verdicts; a repeat visit's first run starts in under a second.
- **F4-E2-S1-T1 · Playwright scenarios.**
- **F4-E2-S1-T2 · Deploy the public demo.**

### F5 — Terminals, watches and event streams in the SDK ⬜

Repository: opencpu-sdk. SDK implementation plan phases 4, 5 and 5b.

#### F5-E1 · Terminals — M · ⬜ (B7b)

**F5-E1-S1 · A shell in the page.** *Accepted when* the prompt appears,
line editing, Ctrl-C and `vi` work, and a resize reaches `stty size`.
- **F5-E1-S1-T1 · `spawn({ tty })`**, `resize`, `'data'`, `capture`.
- **F5-E1-S1-T2 · The terminal in the UI components** (xterm.js inside them, not a package of its own).

**F5-E1-S2 · UI components for web frameworks.** As an application in
React, Svelte or Vue, I drop a terminal, a machine's status line and its
commands' output into my pages. *Accepted when* the same terminal tests
pass through `opencpu/react`, `opencpu/svelte` and `opencpu/vue`, each a
subpath of the `opencpu` package with its framework (and xterm.js) as
optional peer dependencies.
- **F5-E1-S2-T1 · `opencpu/react`**: `<Terminal>`, `<MachineStatus>`, `useMachine`, `useExec`.
- **F5-E1-S2-T2 · `opencpu/svelte`**: the same components, with stores.
- **F5-E1-S2-T3 · `opencpu/vue`**: the same components, with composables.

#### F5-E2 · Watches — S · ⬜

**F5-E2-S1 · Know when files change.** *Accepted when* page writes and a
`git commit` produce coalesced events.
- **F5-E2-S1-T1 · `fs.watch`** with coalescing in the worker.

#### F5-E3 · Event streams — M · ⬜

**F5-E3-S1 · Show users what a machine is doing.** As an application, I
show the machine's status (starting, loading, running, waiting, idle,
stopping, stopped) and its activity as it happens.
*Accepted when* a cold `python3 main.py` through `computer.stream` goes
from `starting` through `loading` (with Python's files) and `running` to
`stopped` with the output in between.
- **F5-E3-S1-T1 · Event bus**: `seq`, buffer, coalescing, fan-out.
- **F5-E3-S1-T2 · Status derivation** from creation steps, `activity` and `destroy`, with the 50 ms hold.
- **F5-E3-S1-T3 · `machine.events`, `machine.stream`, `computer.stream`.**

**F5-E3-S2 · Relay a machine's events to a page.** *Accepted when*
`toSSE` read back by `readEvents` gives the same events, an `EventSource`
reconnects with `Last-Event-ID` and gets the replay, and a slow reader
gets a `gap`.
- **F5-E3-S2-T1 · `toSSE`, `toJSONL`, `toReadableStream`.**
- **F5-E3-S2-T2 · `opencpu/events`** (`readEvents`, `stripAnsi`).

### F6 — E2 Git and Linux course ⬜

Repository: OpenCPU (`examples/git-course`).

#### F6-E1 · Course content — M · ⬜ (E2)

**F6-E1-S1 · Lessons as data.** *Accepted when* each lesson is a folder
of text, setup script and check commands, read by the app without code
changes.
- **F6-E1-S1-T1 · Lesson format.**
- **F6-E1-S1-T2 · Lessons**: the shell and files; commits; branches; merges and conflicts; history; a database with `sqlite3`.

#### F6-E2 · The application — M · ⬜

**F6-E2-S1 · Learn by doing.** *Accepted when* steps check themselves as
the learner works, *Reset lesson* restores its setup, and progress and
files survive a reload.
- **F6-E2-S1-T1 · Layout**: lesson panel and terminal.
- **F6-E2-S1-T2 · Automatic checks** on file changes; reset as root; persistence.

#### F6-E3 · Tests and demo — S · ⬜

**F6-E3-S1 · The course works end to end.** *Accepted when* a Playwright
test completes every lesson, each check passing only after its step,
with `vi`, `less` and Ctrl-C working.
- **F6-E3-S1-T1 · Playwright test**; **F6-E3-S1-T2 · public demo.**

### F7 — Previews ⬜

Repositories: OpenCPU, opencpu-sdk. SDK implementation plan phase 6.

#### F7-E1 · Guest servers for previews — M · 🟡 (U8 part 2)

**F7-E1-S1 · Stream responses and WebSockets from guest servers.**
*Accepted when* a server-sent-events endpoint in the guest arrives in
parts and a WebSocket echo server answers a page.
- **F7-E1-S1-T1 · Streaming**: the response head as soon as it is parsed, then body chunks.
- **F7-E1-S1-T2 · Raw TCP into the guest** for upgraded connections.
- **F7-E1-S1-T3 · Absolute paths outside the Service Worker's scope** (left from U8).

#### F7-E2 · Previews in the SDK — M · ⬜ (B7c)

**F7-E2-S1 · Open a guest server in an iframe.** *Accepted when* an
`http.server` site loads with its assets, a missing server gives 502, and
`'server'` events announce ports.
- **F7-E2-S1-T1 · Service Worker** with machine ids and streamed bodies; `computer.previews.register`.
- **F7-E2-S1-T2 · `serverUrl`** and server events.
- **F7-E2-S1-T3 · WebSockets inside previews** (the injected client).
- **F7-E2-S1-T4 · TCP forwarder** on Node.

#### F7-E3 · Bundler and framework integrations — M · ⬜

**F7-E3-S1 · Previews with one line of config.** As an application built
with Vite, Next.js or another framework, I add the SDK's integration to
my config and previews work: the worker, the Wasm module and the preview
Service Worker are served from my origin, with the headers previews need.
*Accepted when* an example app per integration opens a guest server in a
preview, in development and in a production build.
- **F7-E3-S1-T1 · `opencpu/vite`**: a Vite plugin, which also covers SvelteKit, Nuxt, Astro and other frameworks built on Vite.
- **F7-E3-S1-T2 · `opencpu/next`**: Next.js config and route handlers.
- **F7-E3-S1-T3 · The same for other bundlers** as demand shows (webpack, Rspack).

### F8 — E3 site generator, static ⬜

Repository: OpenCPU (`examples/site-builder`).

#### F8-E1 · Mocked AI — S · ⬜ (E3)

**F8-E1-S1 · A believable builder.** *Accepted when* three prompts choose
three prepared sites streamed step by step, and follow-up prompts edit
them.
- **F8-E1-S1-T1 · Prepared sites** (landing page, portfolio, blog) and keyword selection.
- **F8-E1-S1-T2 · Streaming steps** with delays; follow-up edits.

#### F8-E2 · The application — M · ⬜

**F8-E2-S1 · Watch the site being built.** *Accepted when* the timeline
shows the machine's status, each file and each command as they happen,
the preview reloads on changes, the editor writes into the machine, and
the zip holds the site.
- **F8-E2-S1-T1 · Chat and timeline** from the event stream.
- **F8-E2-S1-T2 · Preview, editor, zip download.**

#### F8-E3 · Tests and demo — S · ⬜

- **F8-E3-S1-T1 · Playwright test** of the criteria; **F8-E3-S1-T2 · public demo.**

### F9 — Node.js runtime on V8 ⬜

Repositories: opencpu-sdk (the runtime layer), OpenCPU (host programs,
host sockets). Decision 1 above.

#### F9-E1 · Foundation — M · ⬜ (N1)

**F9-E1-S1 · Run a Node script.** *Accepted when* `node -e` and
`node script.js` run CommonJS and ESM modules from the guest's files.
- **F9-E1-S1-T1 · Base implementation** of the platform-independent modules (`path`, `events`, `util`, `buffer`, `stream`, `url`, `assert`…): choose an existing one, check its license.
- **F9-E1-S1-T2 · Module loaders**: CommonJS and ESM, `node_modules`, `package.json` `exports`.
- **F9-E1-S1-T3 · `process`, `os`, timers** on the worker's event loop, interleaved with the guest's slices.

#### F9-E2 · `fs` — M · ⬜ (N1)

**F9-E2-S1 · Node and guest programs share files.** *Accepted when*
Node's `fs` tests (sync, async, promises, streams, `watch`) match Node on
Linux, and files written by Node are read by `cat` and the reverse.
- **F9-E2-S1-T1 · Synchronous and asynchronous `fs`** over the host file API (F1-E4).
- **F9-E2-S1-T2 · Streams, `Stats`, errors with errno codes, `fs.watch`** over host watches.

#### F9-E3 · Processes — M · ⬜ (N2)

**F9-E3-S1 · Node runs guest programs, guest programs run Node.**
*Accepted when* `child_process.execSync('python3 -c "print(1)"')` works,
the guest's `sh -c 'node -e …'` works, and pipes connect them.
- **F9-E3-S1-T1 · Host programs** (OpenCPU): an `execve` hook in the `Host` trait for marked executables, handing over the process and its descriptors; tests in Rust.
- **F9-E3-S1-T2 · `child_process`** (`spawn`, `exec`, `execFile`, `fork`, sync variants) over `Process::spawn` and channels.

#### F9-E4 · Network — L · ⬜ (N3)

**F9-E4-S1 · Node servers and clients on the guest's network.**
*Accepted when* a Node `http` server answers `curl` in the guest and a
preview, and Node reaches the guest's servers and (through the gateway)
the internet.
- **F9-E4-S1-T1 · Host sockets in the guest's network** (OpenCPU): listen, accept and connect from the host inside the guest's stack (a new runtime requirement for the SDK's documentation).
- **F9-E4-S1-T2 · `net`, `dgram`, `dns`, `http`, `https`, `tls`.**

**F9-E4-S2 · The rest of what npm and Vite use.** *Accepted when* the
Node test suite's `crypto`, `zlib` and `worker_threads` cases pass.
- **F9-E4-S2-T1 · `crypto`** on WebCrypto plus Wasm for what it lacks.
- **F9-E4-S2-T2 · `zlib`, `worker_threads`.**

#### F9-E5 · The `node` image and its tests — M · ⬜

**F9-E5-S1 · Node behaves like Node.** *Accepted when* the suite of Node
programs produces the same output as Node on Linux, from the SDK and from
the guest's shell, and a Node REPL runs in a terminal.
- **F9-E5-S1-T1 · `node` image**: Alpine with `node`/`npm` entries marked as host programs.
- **F9-E5-S1-T2 · Comparison suite** against Node on Linux.

### F10 — npm and Vite ⬜

Repository: opencpu-sdk (+ images).

#### F10-E1 · `npm install` — L · ⬜ (N4)

**F10-E1-S1 · Install packages.** *Accepted when* `npm install` of a
React project fills `node_modules` through the gateway or the bridge,
lifecycle scripts run through `sh`, and a second install uses the cache.
- **F10-E1-S1-T1 · npm on the layer**; registry access; tarballs; cache.
- **F10-E1-S1-T2 · Lifecycle scripts.**

#### F10-E2 · Native packages — M · ⬜

**F10-E2-S1 · Packages with native binaries work.** *Accepted when*
`esbuild` and Rollup run through their Wasm builds, and the unsupported
native packages are listed in the SDK's documentation.
- **F10-E2-S1-T1 · Resolution rules** choosing Wasm builds; the list.

#### F10-E3 · Vite — M · ⬜

**F10-E3-S1 · A Vite project with hot reload.** *Accepted when* `npm
create vite@latest`, `npm install` and `npm run dev` of a React template
show the app in a preview, an edit updates it through hot reload, and
`npm run build` produces the site.
- **F10-E3-S1-T1 · `npx`**; **F10-E3-S1-T2 · Vite's dev server** over the preview's WebSocket.

### F11 — E3 on Vite ⬜

#### F11-E1 · Site generator on Vite — S · ⬜

**F11-E1-S1 · Generated sites are Vite + React projects.** *Accepted
when* F8's criteria pass with the `node` image, hot reload and a project
download.
- **F11-E1-S1-T1 · Templates as Vite + React projects**; **F11-E1-S1-T2 · switch the machine to `node`.**

### F12 — Accounts and the gateway ⬜

Repositories: `id.atlantic.sh` (to create), OpenCPU (`proxy/`, the bridge).

#### F12-E1 · Accounts at id.atlantic.sh — L · ⬜ (B7d)

**F12-E1-S1 · Sign in and get keys.** *Accepted when* a user signs in,
creates live and test keys (secret and publishable), and registers
origins for publishable keys.
- **F12-E1-S1-T1 · Sign-in and accounts** (users and teams).
- **F12-E1-S1-T2 · Keys and origins**; **F12-E1-S1-T3 · minimal dashboard.**

**F12-E1-S2 · Sessions.** *Accepted when* `POST /v1/sessions` and
`/v1/sessions/public` issue Ed25519-signed tokens with origins, scopes,
`network.allow` and quotas, and the public key is published for gateways.
- **F12-E1-S2-T1 · Token issuance and signing keys**; **F12-E1-S2-T2 · quotas per account.**

#### F12-E2 · The managed gateway — M · 🟡 (U8 part 2, B10)

**F12-E2-S1 · Only authorized sessions reach the internet.** *Accepted
when* tokens are verified from the WebSocket subprotocol, origins and
`allow` are applied, private addresses are refused, expired tokens cannot
open streams, quotas stop a session and usage is metered.
- **F12-E2-S1-T1 · Token checks** in `proxy/`; **F12-E2-S1-T2 · policy and metering.**
- **F12-E2-S1-T3 · Deployment** of the managed gateway: decided (2026-12-07), the Bun server of `proxy/` on an ordinary host, not a Cloudflare Worker, whose `connect()` cannot reach Cloudflare's own addresses (every site behind Cloudflare), port 25 or private addresses, and has no UDP.

#### F12-E3 · The `fetch()` bridge — M · ⬜ (B9)

**F12-E3-S1 · Free HTTP(S) to servers with CORS.** *Accepted when* `pip
install requests` works in the browser without any gateway, and the
operations that cannot work (no CORS, raw TCP) are listed.
- **F12-E3-S1-T1 · Synthetic DNS** recording hostnames.
- **F12-E3-S1-T2 · TLS ended in Wasm** with a per-session CA installed in the images (F2 recipes).
- **F12-E3-S1-T3 · Requests reissued with `fetch()`.**

### F13 — Network and accounts in the SDK ⬜

Repository: opencpu-sdk. SDK implementation plan phase 8.

#### F13-E1 · Network options and keys — M · ⬜ (B7d)

**F13-E1-S1 · Machines reach the internet under a policy.** *Accepted
when* the SDK's network tests pass against a local proxy and the managed
gateway with test keys.
- **F13-E1-S1-T1 · `network` options**, gateways (managed, `{ url }`, host on servers, the bridge).
- **F13-E1-S1-T2 · `apiKey`, `token`, renewal**; **F13-E1-S1-T3 · `createSession`** in `opencpu/server`.

### F14 — Python readiness ⬜

Repository: OpenCPU.

#### F14-E1 · A fast repeat visit — M · 🟡 (B6 leftovers)

**F14-E1-S1 · Python answers in under 1 s on a repeat visit.** *Accepted
when* the browser benchmark measures it and the result is recorded here.
- **F14-E1-S1-T1 · Profile the restore path** (decompression, first slices).
- **F14-E1-S1-T2 · On-demand pages of mapped files** instead of whole libraries.
- **F14-E1-S1-T3 · Faster snapshot decompression** in the browser.

#### F14-E2 · A faster cold start — M · ⬜ (P workstream)

**F14-E2-S1 · Python starts cold in under 2 s in the browser.**
*Accepted when* measured in the browser benchmark.
- **F14-E2-S1-T1 · Profile the cold start** after F1–F3.
- **F14-E2-S1-T2 · First-tier compilation** of blocks (compile sooner, cheaper) and the fixes the profile points to.

#### F14-E3 · Packages — M · ⬜ (I: Python)

**F14-E3-S1 · Install what Python users need.** *Accepted when* `pip
install requests` and `apk add py3-numpy` work in the `python` image with
network, in a Playwright test, and a subset of CPython's test suite runs
in the CLI.
- **F14-E3-S1-T1 · `pip` and `apk` through the gateway and the bridge.**
- **F14-E3-S1-T2 · CPython test subset** in the CLI suite.

### F15 — Beta hardening and release ⬜

Repositories: all.

#### F15-E1 · Security — M · ⬜

**F15-E1-S1 · No way out of a machine.** *Accepted when* the review's
findings are fixed and the fuzzer runs clean for a set time.
- **F15-E1-S1-T1 · Review** of system calls reading guest memory, the worker protocol, the Service Worker, the gateway's address checks.
- **F15-E1-S1-T2 · Fuzzing** of the system call layer with random arguments in the CLI.

#### F15-E2 · Compatibility runs — S · ⬜

**F15-E2-S1 · Every release candidate passes everything.** *Accepted
when* the BusyBox, Python, Ruby, Go and Node suites and E1–E3's tests
pass in Chromium, Firefox and WebKit.

#### F15-E3 · Documentation and releases — M · ⬜

**F15-E3-S1 · Beta 1.0 is published.** *Accepted when* the beta
roadmap's exit criteria hold.
- **F15-E3-S1-T1 · Documentation**: the SDK's published, READMEs and this document updated with measured numbers, a getting-started page per example.
- **F15-E3-S1-T2 · Releases**: OpenCPU crates, `opencpu` 1.0.0-beta.1, versioned images, public demos, the release tag.

---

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
| U8 | 🟡 **External networking**, parts 1 and 2 locally (the rest is F7-E1 and F12-E2). Nonblocking network calls in the `Host` trait (`tcp_connect`, `udp_open`, `net_send`, `net_recv`, `net_poll`, `net_shutdown`, `net_close`) and `HostNet` on top of `std::net`, using qemu's user-network addresses (guest 10.0.2.15, host 10.0.2.2, DNS 10.0.2.3 forwarded to the host resolver, with `/etc/resolv.conf` and `/etc/hosts` in every file system). **Measured.** `nettest.c` (blocking and nonblocking TCP, refusal with `SO_ERROR`, edge-triggered `epoll`, 1 MB echo with both directions saturated, UDP) produces identical output to qemu in tests and in the CLI (0.2 s). The CLI uses 0.08 s of CPU while waiting 2 s for the network. Over the public internet, CLI `busybox nslookup` and `busybox wget` for example.com take 0.06 s each. Alpine Python resolves names, downloads over HTTP and opens HTTPS with the guest's OpenSSL (including pypi.org) in 3.6 s, plus 31 s to start and import `ssl`. Part 2: `WispNet` forwards the same calls over a WebSocket opened by the host using a [Wisp](https://github.com/MercuryWorkshop/wisp-protocol) proxy (v2 with open acknowledgments and UDP, plus OpenCPU's 0xF0 extension for half-closing). `proxy/` contains a server (a Cloudflare Worker using `connect()` and a Bun development server) with DNS over HTTPS and port and origin allowlists. External connections enter the guest through `Process::inbound_connect`. The CLI publishes ports (`-p 8080:8000`), and the playground opens guest servers in a tab (`port/8000/`, through a Service Worker that forwards HTTP to the guest worker). **Measured.** `nettest.c` over Wisp (with an in-test proxy) produces identical output to qemu. In the browser, `nslookup` and `wget` for example.com work through the Bun proxy, and a page served by the guest's `nc -l` opens in a tab. In the CLI, Alpine's `python3 -m http.server` published with `-p` answers the host's `curl` in 20–54 ms per request (ready after 45 s of Python startup) | `pip install`, `gem install`, `go get`, `cargo fetch`, opening a development app in a tab | L |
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

### Browser (B)

| # | Deliverable | Size |
|---|---|---|
| B5 | ✅ `busybox sh` in the React terminal, using a downloaded tar image and a file system mounted in the worker, with Ctrl-C, resizing and timers | S |
| B6 | ✅ **On-demand images and persistent files**. The custom format (`opencpu image`, `Image`) has a header, a zstd-compressed index of the entire tree, and file contents in 256 KiB zstd-compressed chunks. Each image is identified by SHA-256. Mounting reads only the index. A file (`NodeKind::Stored`) is read through the new `Host::image_read` when a program opens, executes or maps it. The syscall waits for the chunk while the host keeps running. In the browser, range requests group adjacent chunks, which Cache Storage keeps by image ID. User changes form an overlay. `Fs::save_files` saves only changes from the image, and the playground writes them to OPFS. Files are available when the shell reloads, and a button clears them. Snapshots layered over an image reference its files by number, list upfront the files required to restore, and are compressed. **Measured.** The Python image is 12.3 MB (gzip tar is 13.5 MB, index is 12 KB). Python reads 7.4 MB before responding to the first line. A snapshot at the prompt is 4.0 MB (down from 53.8 MB). In the browser, the first visit downloads a 4 MB snapshot plus 6 MB of the image and restores in 0.4–0.5 s. Subsequent visits read from cache and open in about 0.3 s (decompressing the snapshot in Wasm takes 130 ms). The shell opens in 40 ms with the 0.66 MB image. In the CLI (`bench/python.py`), going from an image-backed snapshot to the first reply takes 0.223 s (qemu starting Python takes 2.78 s, and the previous 48.8 MB all-inclusive snapshot took 0.101 s, with decompression accounting for the difference). Remaining work (F14-E1): on-demand pages for mapped files, faster decompression; and (backlog) incremental overlays | M |

### Product groundwork

| Item | State |
|---|---|
| Language benchmark | ✅ C, BusyBox, Python, Ruby and Go natively under qemu and in the browser and CLI under OpenCPU (`bench/browser.py`, `bench/languages.py`, `bench/table.py`) |
| SDK design | ✅ `opencpu-sdk/documentation/node`: API, event streams, architecture, runtime requirements, implementation plan |
| Registry | ✅ `registry.atlantic.sh` live (Worker `registry-atlantic`, `/opencpu`, `/health`); empty until F2 |

## Backlog after beta 1.0

Not in any milestone yet. Each becomes an epic when it is scheduled.

| Item | From | Notes |
|---|---|---|
| Cranelift for the native CLI | P5 | Parity with qemu outside the browser; a separate native runtime |
| Traces and the TLB inlined in generated code | P4 | Larger compiled regions, cheaper memory access |
| Compiling hot blocks right after a restore | P6 | The REPL's first input interpreted today |
| Multiple tabs, a file editor in the playground | B8 | Terminals per machine come with F5 |
| Incremental overlays for saved files | B6 | Each save rewrites the tree (a few KB) |
| `SOCK_SEQPACKET`, an enforced `listen` backlog | U7 | |
| `IN_DELETE_SELF` after the last close; `/proc/PID/fd` and `environ` | U9 | |
| BusyBox `fg`/`bg`/`jobs`, `script`, `tmux`, `vim :terminal` checked | U6 | |
| Parallel guest threads (one worker per thread) | Decision 3 | After measurements |
| Languages: C/C++ with `gcc`/`clang` and `make`, PHP (`composer`, `php -S`), Ruby (`bundle install`, `rails new`), Go (`go test`, a served app), Rust (`cargo build`), Java (`-Xint`) | I | Each needs its image, its suite against qemu and its demo |
| System mode (`opencpu-system`) | vision | A full RISC-V `virt` machine booting Linux, reusing the SDK, Node and the network |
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
  standard library, and Node's own behavior for the Node layer.
- **Test products in real browsers.** Every example and every SDK feature
  has Playwright tests in Chromium, Firefox and WebKit.
- **Benchmark each performance story.** Update `bench/` and record the
  numbers here.
- **Keep large packages outside the repository.** Download packages such
  as BusyBox and Python with scripts (`tests/*/fetch.sh`, the image
  recipes) and enable them through environment variables, for licensing
  and size reasons.

## Technical risks

| Risk | Mitigation |
|---|---|
| Wasm32 memory (4 GiB total) | Pages allocated on use (U2), lean images, Memory64 when browsers support it |
| Sequential guest threads make Go and Java slow | Acceptable for the beta's products; workers with shared memory later |
| Browser networking needs a proxy (no sockets) | The managed gateway (F12-E2) and the free `fetch()` bridge (F12-E3) |
| Languages with their own JIT inside the emulator | `-Xint` for compatibility; Node runs on V8 instead (decision 1) |
| Node's API surface (fs edge cases, streams, `crypto`) | An existing implementation of the platform-independent modules; tests against Node on Linux (F9) |
| Large scope | One milestone at a time, each story with an automated acceptance test |
