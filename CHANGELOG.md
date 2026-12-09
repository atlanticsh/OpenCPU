# Changelog

All notable changes to OpenCPU as a whole are documented here: the
project's milestones, the browser example and playground, benchmarks,
documentation and licensing. Each crate keeps its own `CHANGELOG.md` with
its own version history.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project and its crates use
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). In 0.x, a
version that adds features or breaks an API bumps the minor number. Crates
are versioned independently, and a placeholder that only reserves its name
stays at 0.0.0. Versions mark the commits where each stage was complete,
and from 0.7.0 on each one is tagged `vX.Y.Z` in git.

## [Unreleased]

### Removed

- The browser runtime (`opencpu-wasm`, the WebAssembly bindings), the
  image recipes and build (`images/`), the network gateway (`proxy/`),
  the playground (`examples/hello`) and the benchmarks (`bench/`) moved
  to Atlantic's private repository: the browser runtime is Atlantic's
  proprietary product, which its SDK (`opencpu` on npm) downloads from
  Atlantic's servers. This repository's history was rewritten without
  them. Versions published before keep the licenses they were published
  with.

### Changed

- `docs/roadmap.md` is the engine's roadmap: its current state, what
  comes next (releasing `spawn_fork`, guest servers for previews,
  Python's cold start, user mode for Node.js on V8), the completed work
  (U, P, machines) and the backlog. The roadmap to beta 1.0 and its work
  breakdown, Atlantic's product plan, moved to Atlantic's private
  repository; `docs/beta-roadmap.md` is removed.
- `docs/vision.md` is the engine's vision; the product's (its name,
  business model, networking and accounts, product risks) moved to
  Atlantic's private repository.
- The roadmaps record the restructuring (the runtime served by Atlantic,
  the SDK as its loader) and, from before it: Python answering through a
  zygote (beta roadmap F3-E8, `Process::spawn_fork` in `opencpu-user`),
  block digests for images, and the gateway decision (an ordinary host,
  not a Cloudflare Worker).

## [0.9.0] - 2026-12-07

### Added

- Images from recipes (beta roadmap F2): `images/build.sh NAME` builds
  an image from `images/NAME/recipe.toml` (an Alpine release, packages,
  files, a warm command, smoke tests) into `images/out/NAME/VERSION/`:
  `image.img`, `warm.snap`, `manifest.json`, and `sources.json` with
  every package's aports directory and upstream archives. Packages are
  resolved from APKINDEX as `apk add` would, and checked: the index's
  RSA signature, each package's control checksum and data hash, each
  source's SHA-512. The image gets `user` (uid 1000), `/workspace`,
  apk's database and BusyBox's applet links, and a rebuild gives the
  same image. Four recipes: `alpine`, `python`, `judge` (tcc, Python,
  Ruby) and `git` (with bash, less, vim, sqlite3 and an example
  repository).

- The runtime for the SDK (beta roadmap F1), released as
  `opencpu-user` 0.9.0 and `opencpu-wasm` 0.6.0:
  machines in `opencpu-user` and `GuestMachine` in `opencpu-wasm`; the
  roadmap's F1 epics marked done with the tests that accept them.

- `docs/roadmap.md` rewritten as the work breakdown of the beta roadmap:
  each milestone (F1–F15) split into epics, stories with acceptance
  criteria, tasks and subtasks; the completed work kept with its
  measured results; a backlog of what comes after the beta.
- The roadmap to beta 1.0 (`docs/beta-roadmap.md`): fifteen phases from
  the current state to user mode, Python, Node.js on V8, the Node SDK
  and the three example products, with what each needs, its size, its
  exit tests, the critical path and the beta's exit criteria.

- A benchmark of the supported languages (C, BusyBox, Python, Ruby, Go)
  with qemu-riscv64 running natively and OpenCPU running inside the
  browser (`bench/browser.py`, headless Chromium through the
  playground's `bench.html`) and in its CLI (`bench/languages.py`), and
  `bench/table.py`, which draws the results as an image to publish. In
  the browser the JIT takes 2.6-21× qemu's native time; Python from a
  snapshot answers in 257 ms against qemu's 580 ms to start it.

### Changed

- The playground (`examples/hello`) loads its shell and Python from
  OpenCPU's registry (`https://registry.atlantic.sh/opencpu`, or
  `VITE_OPENCPU_REGISTRY`) instead of `public/`: the shell is the
  `alpine` image's BusyBox ash, a login shell as `user` in
  `/home/user`, and Python is the `python` image's warm snapshot. The
  playground's own `about`, `neofetch`, `help` and prompt
  (`/etc/profile.d/playground.sh`) are written over the generic image
  at boot with `GuestProcess.writeFile`; the user's files are still
  kept in the browser.

- Roadmap reordered product first: the SDK (B7a–B7d) and three example
  products built on it (a code judge, a Git and Linux course, a site
  generator) come before Node, more speed and system mode.
- Roadmap: U6 (job control and pseudo-terminals), U9 (file system
  fidelity) and U10 (resources and accounting) are done, checked by four
  new test programs recorded under qemu-riscv64.
- Translated the project vision, CPU requirements and user-mode roadmap
  from Portuguese to English. Renamed the first two documents to
  `docs/vision.md` and `docs/cpu-requirements.md`.

### Removed

- The playground's image builds: `scripts/image.sh`,
  `scripts/python-snapshot.sh`, the `image`, `image:missing` and
  `snapshot:python` scripts, and its own `/etc/passwd`, `/etc/group`,
  `/etc/shells` and `/etc/profile` (the `alpine` image has its own).

## [0.8.0] - 2026-12-05

### Added

- File system images read on demand (roadmap B6): `opencpu image` turns
  a tar archive into an image whose index is read at once and whose files
  come in compressed chunks when a program needs them, by HTTP range
  requests in the browser. The playground's shell boots from a 0.66 MB
  image and keeps the user's files in the browser (OPFS) between visits,
  with a button to reset them; its Python is a 4 MB snapshot over a
  12.3 MB image, of which it fetches 6 MB (instead of a 54 MB snapshot
  holding everything), cached for the next visit. `bench/python.py`
  measures Python from the image and from a snapshot over it: 0.223 s to
  its first answer (0.101 s with the old 48.8 MB snapshot; qemu starting
  Python: 2.78 s).

- Snapshots (roadmap P6): a whole guest system saved and restored, from
  the CLI (`opencpu snapshot`, `run --snapshot`) and in the browser.
  Python with `json`, `ssl` and `sqlite3` imported answers its first
  line 0.101 s after the CLI starts, instead of 15.8 s from scratch and
  2.7 s under qemu-riscv64 (`bench/python.py`); restoring takes 15-50 ms
  in the browser. The playground gets a `python` program, from
  a snapshot built with `bun run snapshot:python` (not committed).

- Network in the browser (roadmap U8): the playground's guests reach the
  internet through a Wisp proxy (`proxy/`: a Cloudflare Worker, plus a
  Bun server for development, `bun run proxy`), with DNS over HTTPS. A
  guest server opens in a browser tab at `port/N/`, through a Service
  Worker. The CLI publishes guest ports with `-p`.

- Complete signals in user mode (roadmap U5): handlers for faults with
  `si_addr`, `sigaltstack`, full `siginfo_t`, queued real-time signals
  and `sigqueue`, checked by a new test program (`sigtest.c`) against
  qemu-riscv64. This closes the user-mode work of milestone 2.
- Ruby 4.0 and Go 1.27 from Alpine run with the same output as under
  qemu-riscv64 (milestone 2): optional tests `tests/ruby.rs` and
  `tests/go.rs` with fetch scripts. A Go program with goroutines, timers,
  a recovered nil-pointer panic and preemption takes 11 s with the JIT
  and 164 s interpreted.
- Local networking in user mode (roadmap U7): Unix sockets and TCP and
  UDP over loopback, checked by a new test program (`socktest.c`) against
  qemu-riscv64. Python serves HTTP with `http.server` and fetches it with
  `urllib` inside the guest.
- The JIT shares compiled code between processes running the same code
  and frees it past 100,000 blocks (roadmap P7); with `fallocate` and
  `flock`, `go build` inside the guest compiles and runs a program in
  17.5 minutes (it did not finish in an hour before).
- Speed (roadmap P2-P4): a translation cache invalidated by page, an IR
  optimizer, and a JIT that compiles hot blocks to WebAssembly, run by
  wasmtime in the CLI and by the browser in the playground. The `cpu`
  benchmark: 53 s interpreted, 4.1 s with the JIT; 6.4 s in the browser.
- The playground compiles hot code (`?jit=0` interprets everything), its
  metrics panel shows compiled blocks, and its worker runs slices of up to
  8 ms without `setTimeout`'s 4 ms clamp between them.

## [0.7.0] - 2026-12-04

### Added

- The first releases on crates.io: `opencpu-ir` 0.4.0,
  `opencpu-decode-riscv` 0.3.0, `opencpu-lift-riscv` 0.5.0,
  `opencpu-interp` 0.4.0 and `opencpu-user` 0.7.1.
- `CHANGELOG.md` for the project and for every crate, and each crate's
  version in `Cargo.toml` set from its history.
- A metrics panel beside the playground's terminal: instructions per
  second with a 30-second sparkline, processes, threads, system calls per
  second, translated blocks and guest memory, sampled every 500 ms by the
  worker.

## [0.6.1] - 2026-12-04

### Fixed

- The playground fits the viewport: on short screens the page was taller
  than the window and scrolled, leaving space at the bottom.

## [0.6.0] - 2026-12-04

### Added

- The OpenCPU playground (`examples/hello`), deployed at
  https://atlantic.sh/opencpu/playground: BusyBox's shell boots on page
  load from a tar image, with `neofetch`, `about` and `help`; a dock
  switches between the shell, two C programs and an uploaded ELF.
- Browser bindings boot a file system image (`GuestProcess.fromImage`) and
  send `SIGWINCH` on resize.

### Fixed

- The example's `.gitignore` rule for the generated `opencpu/` package
  also ignored `src/opencpu/`, so the browser example's worker, runner and
  protocol sources were missing from the repository.

## [0.5.0] - 2026-12-04

### Added

- Threads and `futex`; event I/O (`epoll`, `poll`, `select`, `eventfd`,
  `timerfd`, `signalfd`) and signal timers; `socketpair`. Python's
  `threading` and `asyncio` run.
- `AGENTS.md`: guidance for coding agents and contributors.

## [0.4.0] - 2026-12-03

### Added

- On-demand guest memory: areas with permissions, pages created on first
  touch behind a software TLB, `mprotect`, `mremap`, shared mappings and
  copy-on-write `fork`.
- `LICENSING.md`, `CONTRIBUTING.md` (contributor license agreement) and
  `NOTICE`.

### Changed

- License: the translation core is Apache-2.0, and the platform crates
  (`opencpu-runtime`, `opencpu-user`, `opencpu-system`, `opencpu-wasm`,
  `opencpu-cli`) are AGPL-3.0-only, also offered under a commercial
  license. Everything was MIT before.
- Interpreter-bound programs run 6-21% faster; the Python test went from
  142 s to 60 s.

## [0.3.0] - 2026-12-03

### Added

- Processes, pipes and signals in user mode: BusyBox's interactive shell
  runs, Ctrl-C included.
- Dynamically linked programs: Alpine's Python 3.14 runs.
- The user-mode roadmap (`docs/roadmap.md`, in Portuguese).

## [0.2.0] - 2026-12-03

### Added

- F, D and Zicsr: floating point in software, bit for bit with
  qemu-riscv64; the official riscv-tests (111 tests) pass.
- A terminal line discipline and an in-memory file system loaded from tar
  archives in user mode; BusyBox applets run; `--image`, `--cwd` and
  `--stats` in the CLI.
- Benchmarks (`bench/`) against native code and qemu-riscv64.

## [0.1.0] - 2026-12-02

The first working version: RISC-V code runs end to end through decoder →
lifter → IR → interpreter.

### Added

- RV64IMAC decoder and disassembler checked against llvm-mc, OpenCPU's IR,
  the RV64 lifter and the reference interpreter. The official riscv-tests
  rv64ui, rv64uc, rv64um and rv64ua pass.
- User mode: static RV64 Linux executables run as guest processes.
- The `opencpu run` command.
- WebAssembly bindings and a browser example that runs a RISC-V program
  in a Web Worker with an xterm.js terminal.

## [0.0.0] - 2026-12-02

### Added

- The project: the Cargo workspace, the crate names reserved on crates.io,
  the vision (`docs/vision.md`, originally in Portuguese) with two execution
  models, user mode and system mode, and what a CPU requires from the IR
  (`docs/cpu-requirements.md`).

## Crate versions

| Crate | Version | License |
|---|---|---|
| [`opencpu-ir`](crates/opencpu-ir/CHANGELOG.md) | 0.4.0 | Apache-2.0 |
| [`opencpu-decode-riscv`](crates/opencpu-decode-riscv/CHANGELOG.md) | 0.3.0 | Apache-2.0 |
| [`opencpu-lift-riscv`](crates/opencpu-lift-riscv/CHANGELOG.md) | 0.5.0 | Apache-2.0 |
| [`opencpu-interp`](crates/opencpu-interp/CHANGELOG.md) | 0.4.1 | Apache-2.0 |
| [`opencpu-opt`](crates/opencpu-opt/CHANGELOG.md) | 0.1.0 | Apache-2.0 |
| [`opencpu-backend-wasm`](crates/opencpu-backend-wasm/CHANGELOG.md) | 0.1.0 | Apache-2.0 |
| [`opencpu-user`](crates/opencpu-user/CHANGELOG.md) | 0.9.0 | AGPL-3.0-only |
| [`opencpu-cli`](crates/opencpu-cli/CHANGELOG.md) | 0.5.0 | AGPL-3.0-only |
| `opencpu`, `opencpu-decode-aarch64`, `opencpu-decode-x86`, `opencpu-lift-aarch64`, `opencpu-lift-x86`, `opencpu-backend-cranelift` | 0.0.0 (placeholders) | Apache-2.0 |
| `opencpu-runtime`, `opencpu-system` | 0.0.0 (placeholders) | AGPL-3.0-only |

[Unreleased]: https://github.com/atlanticsh/OpenCPU/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.9.0
[0.8.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.8.0
[0.7.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.7.0
[0.6.1]: https://github.com/atlanticsh/OpenCPU/tree/ef20d06
[0.6.0]: https://github.com/atlanticsh/OpenCPU/tree/b7c8d6c
[0.5.0]: https://github.com/atlanticsh/OpenCPU/tree/528b2a6
[0.4.0]: https://github.com/atlanticsh/OpenCPU/tree/7d02ef4
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/889c5e2
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/e1405a5
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/477cd89
[0.0.0]: https://github.com/atlanticsh/OpenCPU/tree/ce8a81c
