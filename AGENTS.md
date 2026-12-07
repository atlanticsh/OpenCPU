# AGENTS.md

Guidance for AI coding agents (and humans) working in this repository.

## What this is

OpenCPU is a CPU translation core in Rust: **decoders → lifters → OpenCPU IR
→ interpreter / backends**, with WebAssembly as the first-class backend and
Cranelift for native. On top of it, platforms run Linux programs:

- **User mode** (`opencpu-user`): runs one RISC-V Linux program, answering its
  system calls itself (no kernel), with an in-memory file system, processes,
  pipes, signals and a terminal. It is the base of a WebContainers-like
  product that runs real Linux binaries (Alpine riscv64 packages) in the
  browser, unmodified.
- **System mode** (`opencpu-system`, not started): a full RISC-V `virt`
  machine that boots Linux.

The guest ISA today is RV64GC. AArch64 and x86 decoders/lifters are
placeholders. Node.js is not emulated: it will run on the browser's V8 with a
JS layer over the user-mode file system and process table.

Read the [roadmap to beta 1.0](docs/beta-roadmap.md) for the milestones,
the [roadmap's work breakdown](docs/roadmap.md) for their epics, stories and
tasks, the current state and the completed work
(U, P, B, N, I) and the [project vision](docs/vision.md) for product direction.

## Layout

| Path | Contents |
|---|---|
| `crates/opencpu-ir` | The IR: blocks, values, operations, register tables |
| `crates/opencpu-decode-riscv` | RV64GC decoder and disassembler |
| `crates/opencpu-lift-riscv` | RISC-V → IR lifter; riscv-tests, differential and `llvm-mc` tests |
| `crates/opencpu-interp` | Reference IR interpreter (`no_std`), `Memory` trait |
| `crates/opencpu-user` | User mode: ELF loader, syscalls, memory, fs, processes, signals, tty |
| `crates/opencpu-cli` | `opencpu` binary (`opencpu run [--image TAR] [--cwd DIR] [-p PORT:GUEST] [--stats] [--strace] PROGRAM`, `opencpu run --snapshot FILE`, `opencpu snapshot -o FILE PROGRAM`, `opencpu image -o FILE.img ARCHIVE.tar`) |
| `crates/opencpu-wasm` | `wasm-bindgen` bindings for the browser: `GuestProcess` (one program on a terminal) and `GuestMachine` (machines for the SDK) |
| `crates/opencpu-opt` | IR optimizer (forwarding, folding, dead writes and code) |
| `crates/opencpu-backend-wasm` | IR → WebAssembly modules (the JIT's code generator); differential test under wasmtime |
| `crates/opencpu-runtime`, `-system`, `-backend-cranelift`, `-*-aarch64`, `-*-x86`, `opencpu` | Placeholders that reserve the crate names |
| `images/` | Image recipes (`NAME/recipe.toml`) and their build (`build.sh`, Bun): Alpine packages → `image.img`, `warm.snap`, `manifest.json`, `sources.json` for the registry (AGPL-3.0) |
| `examples/hello` | Browser demo: Vite + React + xterm.js, guest in a Web Worker (Bun) |
| `proxy/` | Wisp proxy for the browser's network: Cloudflare Worker and a Bun dev server (AGPL-3.0) |
| `bench/` | Benchmarks against native and `qemu-riscv64` |
| `docs/` | Vision, CPU requirements of the IR, roadmap to beta 1.0 (milestones), roadmap (epics, stories, tasks) |
| `linkedin/` | Local marketing drafts, gitignored: never commit or edit |

## Commands

```sh
cargo build --workspace
cargo test --workspace                       # fast; optional suites skip themselves
cargo clippy --workspace --all-targets       # must be clean
cargo fmt --all                              # run before committing
cargo build --release -p opencpu-wasm --target wasm32-unknown-unknown   # must keep building
crates/opencpu-wasm/tests/run-node.sh        # GuestMachine from Node (wasm-bindgen CLI, Node 20+)
images/build.sh NAME                         # an image from images/NAME/recipe.toml (downloads packages and sources)
(cd images && bun test)                      # the image build's tests
```

Images are published by the registry repository's `bun run publish`
(see its `AGENTS.md`); publishing to production happens only when the
user asks.

Run the slow suites in release mode. Optional suites need programs that are
**downloaded, never committed** (GPL/PSF licensed); they skip unless the
variable is set, and fail if the `REQUIRE` variant is set:

| Suite | Fetch | Variables |
|---|---|---|
| BusyBox | `crates/opencpu-user/tests/busybox/fetch.sh DIR` | `OPENCPU_BUSYBOX=DIR/busybox`, `OPENCPU_REQUIRE_BUSYBOX=1` |
| Python 3 (Alpine) | `crates/opencpu-user/tests/python/fetch.sh DIR` | `OPENCPU_PYTHON=DIR/python.tar`, `OPENCPU_REQUIRE_PYTHON=1` (about 60 s in release) |
| Ruby (Alpine, ~9 MB) | `crates/opencpu-user/tests/ruby/fetch.sh DIR` | `OPENCPU_RUBY=DIR/ruby.tar`, `OPENCPU_REQUIRE_RUBY=1` |
| Go (Alpine, ~54 MB) | `crates/opencpu-user/tests/go/fetch.sh DIR` | `OPENCPU_GO=DIR/go.tar`, `OPENCPU_REQUIRE_GO=1` |
| Encodings vs. LLVM | needs `llvm-mc` | `LLVM_MC`, `OPENCPU_REQUIRE_LLVM_MC=1` |
| Differential fuzzing | — | `OPENCPU_DIFF_CASES`, `OPENCPU_DIFF_WORDS` (more cases) |
| Optimizer / JIT vs. interpreter | — | `OPENCPU_OPT_CASES`, `OPENCPU_JIT_CASES` (more cases) |

Ask before downloading anything new, and say what, from where and how big.

## How tests work

- **Expected outputs come from real Linux behavior**, recorded under
  `qemu-riscv64`, never written by hand or guessed. To add a user-mode check,
  write a C program in `crates/opencpu-user/tests/programs/`, add it to
  `build.sh` (which builds it with clang + Alpine's musl and records
  `.out`/`.status` with qemu), and compare in `tests/run.rs`. The `.elf`,
  `.out` and `.status` files are committed; `build.sh` documents the needed
  `MUSL` and `COMPILER_RT` packages.
- When a program's output differs between qemu and OpenCPU, OpenCPU is wrong
  unless the difference comes from the host (qemu shows host paths in
  `/proc/self/exe`, for example); avoid printing such values.
- Lifter changes are checked by the official riscv-tests
  (`crates/opencpu-lift-riscv/tests/riscv-tests/build.sh`), the differential
  test against an independent reference model, and `llvm-mc` encodings.
- `TestHost` in `tests/run.rs` has a deterministic clock and randomness.
- The JIT is tested three ways: `opencpu-backend-wasm`'s differential test
  (random blocks compiled and run under wasmtime against the interpreter),
  the `*_jit` variants of the user-mode tests (every block compiled from
  its first run; they need the `wasmtime` feature, which a workspace build
  turns on through the CLI), and the playground in a browser.

## Code conventions

- Rust 2024, `#![forbid(unsafe_code)]` in every crate; keep it that way.
- `opencpu-interp` is `no_std` + `alloc`; it favors clarity, since it is the
  reference the JIT backends will be tested against. Speed comes from the JIT
  (roadmap P2-P4), not from making the interpreter clever.
- Write code, comments, documentation and commit messages in **English**.
- Doc comments explain *why* and the Linux behavior being matched; system
  calls note where they deliberately differ from Linux.
- Unknown system calls return `-ENOSYS`; unsupported flags return `-EINVAL`
  rather than being silently misinterpreted.
- Nothing may block the host: a system call that must wait returns
  `SyscallResult::Block` and is retried; the host is only reached through the
  `Host` trait (this is what makes the browser possible).
- Keep docs in step with code: the crate README's feature list,
  `tests/programs/README.md`, and `docs/roadmap.md` (mark accepted
  stories ✅ with measured numbers, not estimates, and keep its
  current-state table true).
- Benchmarks: compare old and new builds alternately on the same machine;
  the development machine is often busy, so single absolute timings mislead.

## Licensing

- Core crates (IR, decoders, lifters, optimizer, interpreter, backends,
  `opencpu`): **Apache-2.0**.
- Platform crates (`opencpu-runtime`, `opencpu-user`, `opencpu-system`,
  `opencpu-wasm`, `opencpu-cli`): **AGPL-3.0-only**, also sold under a
  commercial license; contributions need the CLA (see
  [LICENSING.md](LICENSING.md) and [CONTRIBUTING.md](CONTRIBUTING.md)).
- A new crate takes the license of its group: set `license` in its
  `Cargo.toml` and copy the matching text to its `LICENSE` file.
- Never commit third-party binaries whose license requires it to be
  distributed with sources (BusyBox, Python, Alpine packages); fetch them
  with scripts. musl and compiler-rt are linked into the test programs under
  their permissive licenses, credited in `tests/programs/README.md`.

## Versions and changelogs

- Every crate has a `CHANGELOG.md`, and the repository has one for the
  project as a whole (example, benchmarks, docs, licensing, releases).
  Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), in
  English.
- Every change that a user of a crate or of the project would notice gets
  an entry under `## [Unreleased]` in the changelogs it touches, in the
  same commit: `Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`,
  `Security`. Internal refactors and tests alone do not need one.
- Crates are versioned independently with Semantic Versioning. While in
  0.x, a breaking change bumps the minor version (0.1 → 0.2) and anything
  else the patch version. A placeholder that only reserves its name stays
  at 0.0.0.
- A crate's `version` in `Cargo.toml` is its last released version, and
  the `[workspace.dependencies]` entries must match it. Bump it only when
  releasing: move the `Unreleased` entries under the new version and
  date, update the root changelog's crate table, and tag the release
  (`vX.Y.Z` for the project). Releasing and publishing to crates.io or npm
  happen only when the user asks.

## Git

- Commit only when asked; push only when asked. Work on `main` unless told
  otherwise.
- Commit messages: imperative subject in English ("Add on-demand guest
  memory with areas and permissions"), then a body describing what changed
  and why, with measured results when relevant.
- Do not commit build products (`target/`, `images/out/`, `images/.cache/`,
  `examples/hello/opencpu/`,
  `examples/hello/public/*.elf`, and `examples/hello/public/*.tar`,
  `*.img` and `*.snap`, which hold GPL BusyBox, Python and Alpine
  packages), core dumps, or anything in `linkedin/`.
