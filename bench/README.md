# OpenCPU benchmarks

Wall time of the same RISC-V programs natively (x86-64 build of the same C
source), under qemu-riscv64 (user mode, TCG JIT) and under OpenCPU (CLI,
release build, interpreter only).

## Run

```sh
# RISC-V and native builds of src/*.c (MUSL and COMPILER_RT as in
# crates/opencpu-user/tests/programs/build.sh)
bench/build.sh
cargo build --release -p opencpu-cli
BUSYBOX=/path/to/busybox bench/run.py
```

`run.py` prints a Markdown table: the median of `RUNS` runs (default 3)
after one warm-up. `opencpu run --stats PROGRAM` reports guest
instructions, blocks and instructions per second.

## Programs

| Program | What it does |
|---|---|
| `cpu` | Prime sieve to 2 M, 20 M rounds of a 64-bit hash, `qsort` of 300 k integers |
| `fp` | 300×300 Mandelbrot and 100 k steps of a 5-body simulation, in `double` |
| `syscall` | 100 k `getppid`, 100 k one-byte writes to `/dev/null`, 50 k `stat`, 5 k file create/write/unlink |
| BusyBox | `true` (start-up), `sha256sum` of 4 MB, `sort` of 50 k lines, an `awk` floating-point loop |

## Results

Measured on 2026-12-03, AMD Ryzen 5 1600 (6 cores, 3.7 GHz), qemu 11.1.2,
OpenCPU interpreter (no JIT yet). Median of 3 runs. Outputs were identical.

| Case | Native | qemu-riscv64 | OpenCPU | OpenCPU / qemu |
|---|---|---|---|---|
| cpu | 0.088 s | 1.748 s | 71.116 s | 40.7× |
| fp | 0.037 s | 0.383 s | 16.034 s | 41.9× |
| syscall | 0.273 s | 0.400 s | 1.196 s | 3.0× |
| busybox true | — | 0.007 s | 0.028 s | 4.2× |
| sha256sum 4 MB | — | 0.157 s | 23.764 s | 151.7× |
| sort 50k lines | — | 0.888 s | 47.575 s | 53.6× |

(The `awk` row was still running when this table was recorded.)

### Reading the numbers

- **Instruction-heavy code is about 40× slower than qemu**, which compiles
  guest code to native code (TCG). OpenCPU interprets every IR operation:
  `opencpu run --stats` reports about 15 M guest instructions per second on
  `cpu` (963 M instructions in 209 M blocks of 4.6 instructions, ~300 ns per
  block).
- **Software floating point costs no more than integer code** relative to
  qemu (42× vs 41×).
- **System calls are close to qemu (3×)**: answering them in memory is
  cheap; the cost is in executing instructions.
- **`sha256sum` is the worst case (152×)**: its loop is mostly 32-bit
  operations, each lifted to several IR operations (truncate, operate,
  sign-extend), and every load and store looks its page up in a `BTreeMap`.

### Where to gain

1. Interpreter: a last-page cache for guest memory, a faster hash for the
   block cache, fewer IR operations for `*w` instructions (estimated 2-4×).
2. A JIT (Wasm in the browser, Cranelift natively) for hot blocks: the
   remaining gap to qemu.
