# Changelog

All notable changes to `opencpu-opt` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The crate is a placeholder that reserves its name; it has no functionality
yet.

## [Unreleased]

## [0.1.0] - 2026-12-05

### Added

- `optimize`: register forwarding, constant folding and simplification
  (with the interpreter's own evaluation), dead register writes that keep
  faults precise, and dead code elimination. The interpreter runs the
  `cpu` and `fp` benchmarks 1.3× faster.

### Changed

- License: Apache-2.0 (was MIT).

## [0.0.0] - 2026-12-02

### Added

- The crate name, reserved on crates.io (no functionality).

[Unreleased]: https://github.com/atlanticsh/OpenCPU/commits/main/crates/opencpu-opt
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.8.0/crates/opencpu-opt
[0.0.0]: https://crates.io/crates/opencpu-opt/0.0.0
