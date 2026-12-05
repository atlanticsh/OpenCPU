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

Measured on 2026-12-04, AMD Ryzen 5 1600 (6 cores, 12 threads), qemu
11.1.2, OpenCPU with the JIT (hot blocks compiled to WebAssembly and run by
wasmtime, which compiles modules in parallel). Median of 3 runs. Outputs
were identical, except `syscall`'s, which adds up `getppid()` (the host's
parent under qemu).

| Case | Native | qemu-riscv64 | OpenCPU | OpenCPU / qemu |
|---|---|---|---|---|
| cpu | 0.086 s | 1.539 s | 4.373 s | 2.8× |
| fp | 0.030 s | 0.598 s | 5.530 s | 9.2× |
| syscall | 0.162 s | 0.259 s | 0.428 s | 1.7× |
| busybox true | — | 0.015 s | 0.018 s | 1.1× |
| sha256sum 4 MB | — | 0.137 s | 0.963 s | 7.0× |
| sort 50k lines | — | 0.828 s | 5.010 s | 6.1× |
| awk float loop | — | 1.571 s | 11.267 s | 7.2× |

Before the JIT (2026-12-03, interpreter only) the same cases took 71 s,
16 s, 1.2 s, 0.028 s, 23.8 s, 47.6 s and 107 s: 40-150× slower than qemu.

### Reading the numbers

- **Integer code runs within 3× of qemu** (`cpu`: 963 M instructions at
  about 220 M per second, against 17.7 M interpreted).
- **Floating point is the slowest**: every floating-point operation is a
  call to the software implementation (exact IEEE flags and rounding modes
  for every guest), not a host instruction.
- **Memory accesses are helper calls** too; inlining the TLB lookup in the
  generated code is the next step.
- In the browser, V8 runs the same modules: `cpu` took 6.4 s in the
  playground (`time cpu`).

## Python start-up

`bench/python.py` (with `PYTHON_TAR` from
`crates/opencpu-user/tests/python/fetch.sh`) times how long Python 3.14
from Alpine takes, from launch, to answer its first line with `json`,
`ssl` and `sqlite3` imported: under qemu-riscv64 (`-c`), under OpenCPU
from scratch (`-c`), and under OpenCPU from a snapshot taken at the
prompt after those imports (`opencpu snapshot`, then `run --snapshot`
and one line typed). OpenCPU reads Python from an image (`opencpu
image`), as the browser does, and the snapshot is made over it. Cases
alternate run by run; median of 5.

Measured on 2026-12-05, same machine and qemu as above, OpenCPU with the
JIT:

| Case | Time to first answer | vs. qemu |
|---|---|---|
| qemu-riscv64 | 2.781 s | 1.00× |
| OpenCPU, from scratch | 15.958 s | 5.74× |
| OpenCPU, from a snapshot | 0.223 s | 0.08× |

The image is 12.3 MB (the tar: 34.9 MB, 13.5 MB gzipped); Python reads
7.4 MB of it to answer. The snapshot over it is 2.9 MB, compressed. From
it, OpenCPU answers 12 times sooner than qemu starting Python.

Before images (same day), the snapshot held every file: 48.8 MB
uncompressed, answering in 0.101 s. The 0.12 s more now are decompressing
(the snapshot, and the libraries Python has mapped, 5.7 MB of the
image's chunks, with zstd in pure Rust): a download 17 times smaller for
a tenth of a second.
