# Changelog

All notable changes to `opencpu-ir` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Versions after
0.0.0 mark the commits where each stage was complete; 0.4.0 is the first of
them published to crates.io.

## [Unreleased]

## [0.4.0] - 2026-12-03

### Changed

- License: Apache-2.0 (was MIT).

## [0.3.0] - 2026-12-03

### Added

- A `Float` operation with IEEE 754 semantics on bit patterns, an explicit
  rounding mode and the exception flags in its result, with
  `FloatFormat`, `FloatOp` and `RoundingMode`.

## [0.2.0] - 2026-12-02

### Added

- Atomic read-modify-write and compare-and-swap operations with a memory
  order.
- A `misaligned_access` trap.

## [0.1.0] - 2026-12-02

The first functional version: the intermediate representation that guest
instructions are lifted to.

### Added

- Blocks of guest instructions with typed, block-local SSA values.
- Integer, memory, fence and trap operations, and five terminators.
- A builder that type-checks every operation, `Block::validate` for blocks
  built by other means, and a readable text format for printing blocks.
- Division by zero and `MIN / -1` are left undefined, as preconditions
  the lifter must rule out.

## [0.0.0] - 2026-12-02

### Added

- The crate name, reserved on crates.io (no functionality).

[Unreleased]: https://github.com/atlanticsh/OpenCPU/commits/main/crates/opencpu-ir
[0.4.0]: https://github.com/atlanticsh/OpenCPU/tree/6e6ff26/crates/opencpu-ir
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/65e8e1e/crates/opencpu-ir
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/cd4da29/crates/opencpu-ir
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/2746024/crates/opencpu-ir
[0.0.0]: https://crates.io/crates/opencpu-ir/0.0.0
