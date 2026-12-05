# Changelog

All notable changes to `opencpu-backend-wasm` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The crate is a placeholder that reserves its name; it has no functionality
yet.

## [Unreleased]

## [0.1.0] - 2026-12-05

### Added

- `compile`: IR blocks to one WebAssembly module, a function per block,
  with registers in locals, tail calls between blocks through a
  per-process lookup table, helper imports for memory and floating point,
  and precise faults. `supported` tells which blocks it can compile. A
  differential test runs random blocks under wasmtime against the
  interpreter.

### Changed

- License: Apache-2.0 (was MIT).

## [0.0.0] - 2026-12-02

### Added

- The crate name, reserved on crates.io (no functionality).

[Unreleased]: https://github.com/atlanticsh/OpenCPU/commits/main/crates/opencpu-backend-wasm
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.8.0/crates/opencpu-backend-wasm
[0.0.0]: https://crates.io/crates/opencpu-backend-wasm/0.0.0
