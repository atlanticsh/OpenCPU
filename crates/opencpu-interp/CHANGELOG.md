# Changelog

All notable changes to `opencpu-interp` are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
crate uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Versions after 0.0.0 mark the commits where each stage was complete; 0.4.0
is the first of them published to crates.io.

## [Unreleased]

## [0.4.1] - 2026-12-05

### Added

- `eval` and `float` are public, so that other tools (the optimizer's
  constant folding, the JIT's helpers) give operations exactly the
  interpreter's meaning.
- `RegFile::set_bytes`, to load every register from raw bytes.

## [0.4.0] - 2026-12-03

### Added

- `Memory::load` and `Memory::store`: sized fast paths that memories can
  override, used by the interpreter for accesses of up to 8 bytes.

### Changed

- License: Apache-2.0 (was MIT).

## [0.3.0] - 2026-12-03

### Added

- Floating point in software with `rustc_apfloat` (LLVM's APFloat) and an
  exact square root, so results and flags never depend on the host FPU.
  Overflow under directed rounding, which APFloat does not flag, is
  detected with a wide-exponent format.

## [0.2.0] - 2026-12-02

### Added

- Atomic read-modify-write and compare-and-swap, run as plain
  read-modify-write, since one guest thread runs at a time.

## [0.1.0] - 2026-12-02

The first functional version: the reference interpreter for OpenCPU IR.

### Added

- `Interpreter`, which runs IR blocks against a `RegFile` laid out from
  the guest's register table and any guest memory implementing `Memory`.
- Precise faults: when an operation faults or traps, the register writes
  of the faulting instruction are undone.
- `FlatMemory`, a contiguous guest memory.

## [0.0.0] - 2026-12-02

### Added

- The crate name, reserved on crates.io (no functionality).

[Unreleased]: https://github.com/atlanticsh/OpenCPU/commits/main/crates/opencpu-interp
[0.4.1]: https://github.com/atlanticsh/OpenCPU/tree/v0.8.0/crates/opencpu-interp
[0.4.0]: https://github.com/atlanticsh/OpenCPU/tree/7d02ef4/crates/opencpu-interp
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/65e8e1e/crates/opencpu-interp
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/cd4da29/crates/opencpu-interp
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/2746024/crates/opencpu-interp
[0.0.0]: https://crates.io/crates/opencpu-interp/0.0.0
