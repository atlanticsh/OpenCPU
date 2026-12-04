# Changelog

All notable changes to `opencpu-lift-riscv` are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
crate uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Versions after 0.0.0 mark the commits where each stage was complete; 0.5.0
is the first of them published to crates.io.

## [Unreleased]

## [0.5.0] - 2026-12-03

### Changed

- License: Apache-2.0 (was MIT).

## [0.4.0] - 2026-12-03

### Added

- F and D extensions: `f0`-`f31` and `fcsr`, NaN-boxed singles, the
  dynamic rounding mode (illegal instruction on a bad `frm`), and
  exception flags accumulated into `fflags`.
- Zicsr: the `fflags`, `frm`, `fcsr`, `cycle`, `time` and `instret` CSRs.
- Tests: the official rv64uf and rv64ud suites pass (111 riscv-tests in
  all), and `fpdiff`, 3,000 random floating-point instructions in every
  rounding mode, matches qemu-riscv64 bit for bit, flags included.

## [0.3.0] - 2026-12-02

### Added

- M extension: RISC-V division semantics (division by zero, `MIN / -1`)
  built with selects around the IR's undefined cases.
- A extension: LR/SC emulated with compare-and-swap over three
  reservation registers appended to the register table; misaligned
  atomics trap.
- Tests: the official rv64um and rv64ua suites pass (88 riscv-tests in
  all).

## [0.2.0] - 2026-12-02

### Added

- C extension: the real instruction length for the next pc, link
  addresses and exits. With C, jump targets are always 2-byte aligned, so
  misaligned-fetch exceptions cannot occur.
- Tests: the official rv64ui and rv64uc suites (56 tests, pinned commit)
  are built for Linux user mode and pass; the differential test covers
  compressed instructions.

## [0.1.0] - 2026-12-02

The first functional version: RV64I lifted to OpenCPU IR blocks.

### Added

- RV64I and Zifencei: `x0` resolved, call/return hints marked, fences
  mapped to the weakest IR ordering, and blocks ending precisely before
  an undecodable instruction. `fence.i` asks the runtime to drop cached
  translations.
- Tests: a differential test of the lifter and interpreter against an
  independent RV64I reference model over 200,000 random instructions.

## [0.0.0] - 2026-12-02

### Added

- The crate name, reserved on crates.io (no functionality).

[Unreleased]: https://github.com/atlanticsh/OpenCPU/commits/main/crates/opencpu-lift-riscv
[0.5.0]: https://github.com/atlanticsh/OpenCPU/tree/6e6ff26/crates/opencpu-lift-riscv
[0.4.0]: https://github.com/atlanticsh/OpenCPU/tree/65e8e1e/crates/opencpu-lift-riscv
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/cd4da29/crates/opencpu-lift-riscv
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/678514d/crates/opencpu-lift-riscv
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/2746024/crates/opencpu-lift-riscv
[0.0.0]: https://crates.io/crates/opencpu-lift-riscv/0.0.0
