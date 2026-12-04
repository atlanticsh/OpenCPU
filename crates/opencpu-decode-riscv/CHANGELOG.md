# Changelog

All notable changes to `opencpu-decode-riscv` are documented here. The
format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
the crate uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Versions after 0.0.1 mark the commits where each stage was complete; 0.3.0
is the first of them published to crates.io.

## [Unreleased]

## [0.3.0] - 2026-12-03

### Changed

- License: Apache-2.0 (was MIT).

## [0.2.0] - 2026-12-03

### Added

- F and D extensions: single- and double-precision loads, stores,
  arithmetic, fused multiply-add, sign injection, min/max, comparisons,
  classification, conversions and moves, and the compressed
  floating-point loads and stores.
- Zicsr: the CSR instructions.
- Checked against llvm-mc on 2 million random 32-bit words and on every
  16-bit parcel.

## [0.1.0] - 2026-12-02

### Added

- M extension: the 13 multiplication and division instructions.
- A extension: LR/SC and the 18 AMOs, with their `aq`/`rl` ordering bits.
  All 89 RV64IMA + Zifencei mnemonics agree with llvm-mc.

## [0.0.1] - 2026-12-02

The first functional version, published on crates.io.

### Added

- RV64I and Zifencei decoder. Instructions decode into format-grouped
  variants with sign-extended immediates and byte offsets.
- Disassembly in llvm-mc's no-aliases syntax.
- A `DecodeError` for each kind of bad encoding: compressed, truncated,
  over-long and illegal.
- Reserved `fence`/`fence.i` fields are ignored, and `ori` with `rd = x0`
  decodes as a HINT, as the specification requires.
- C extension (RV64C without the D-extension loads and stores): 16-bit
  instructions decode to the base instruction they expand to, with length
  2. Reserved encodings are rejected and HINTs decode as no-ops. All 49,152
  compressed parcels agree with llvm-mc's expansion.
- `no_std`, no dependencies, builds for `wasm32`.

## [0.0.0] - 2026-12-02

### Added

- The crate name, reserved on crates.io (no functionality).

[Unreleased]: https://github.com/atlanticsh/OpenCPU/commits/main/crates/opencpu-decode-riscv
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/6e6ff26/crates/opencpu-decode-riscv
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/65e8e1e/crates/opencpu-decode-riscv
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/cd4da29/crates/opencpu-decode-riscv
[0.0.1]: https://crates.io/crates/opencpu-decode-riscv/0.0.1
[0.0.0]: https://crates.io/crates/opencpu-decode-riscv/0.0.0
