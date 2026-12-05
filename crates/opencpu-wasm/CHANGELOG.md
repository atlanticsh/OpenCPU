# Changelog

All notable changes to `opencpu-wasm` are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
crate uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Versions mark the commits where each stage was complete; the crate is not
published to crates.io or npm yet (`publish = false`).

## [Unreleased]

### Added

- `GuestImage`: an image (`opencpu image`) read in pieces. `indexEnd`
  and the constructor take its first bytes; `wanted()` lists the pieces
  the guest waits for and `provide` hands them over. `fromImage` starts
  a program in it and `restore` goes on from a snapshot made over it,
  both `undefined` until the pieces they need are here.
  `GuestImage.load_files` starts from files saved with
  `GuestProcess.save_files`, and `files_generation` tells when they
  changed. `GuestProcess.unpackSnapshot` decompresses a snapshot once,
  and `snapshotImage` names the image it needs.

### Changed

- `GuestProcess.fromImage` takes a `GuestImage`; the tar archive version
  is now `fromTar`.

- `GuestProcess.fromSnapshot` goes on from a saved system (showing its
  saved screen through the output callback), `snapshot()` saves one, and
  `waiting_for_input` tells whether a program waits for the keyboard.

- The network through a Wisp proxy whose WebSocket JavaScript owns:
  `enable_network`, `net_wants_link`, `net_link_opened`,
  `net_link_closed`, `net_receive` and `net_take_frames`.
- Guest servers reached from the page: `listening_ports`,
  `inbound_connect`, `inbound_write`, `inbound_read`, `inbound_shutdown`
  and `inbound_close`.

- `enable_jit`: compiles hot guest code to WebAssembly, run by the
  browser's own engine (needs tail calls: Chrome 112, Firefox 121, Safari
  18.2). Compiled modules call this module's exported helpers
  (`ocpu_jit_*`) directly. `blocks_compiled` getter. Starting the JIT
  over drops its memory, table and instances, which the browser then
  collects.

## [0.4.1] - 2026-12-04

### Added

- Getters for metrics: `instructions_executed`, `syscalls_executed`,
  `blocks_translated`, `process_count`, `thread_count`, `memory_used` and
  `memory_reserved`.

## [0.4.0] - 2026-12-04

### Added

- `GuestProcess.fromImage`: unpacks a tar archive as the guest's file
  system and starts a program from it (a shell that starts the others).

### Changed

- `set_window_size` sends `SIGWINCH` to the foreground programs when the
  size changes, so full-screen programs such as `vi` redraw.
- License: AGPL-3.0-only, also offered under a commercial license (was
  MIT).

## [0.3.0] - 2026-12-03

### Added

- `wait_ms`: after `StepResult.Blocked`, the time until a guest timer is
  due, so a worker sleeps until input arrives or the timer expires.

## [0.2.0] - 2026-12-03

### Added

- `push_input` for keystrokes (the guest's line discipline handles echo,
  editing and Ctrl-C) and `set_window_size`.

### Changed

- `step` returns `StepResult.Running`, `Blocked` (waiting for input) or
  `Exited`, instead of a boolean.

## [0.1.0] - 2026-12-02

The first version: JavaScript bindings (`wasm-bindgen`) for user mode.

### Added

- `GuestProcess`: loads a static RV64 Linux executable, with an output
  callback for stdout and stderr.
- `step(maxBlocks)`, so a Web Worker can run the guest in slices.
- `exit_status`, `exit_description` and `blocks_executed`.

[Unreleased]: https://github.com/atlanticsh/OpenCPU/compare/v0.7.0...HEAD
[0.4.1]: https://github.com/atlanticsh/OpenCPU/tree/v0.7.0/crates/opencpu-wasm
[0.4.0]: https://github.com/atlanticsh/OpenCPU/tree/06795b2/crates/opencpu-wasm
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/f2b5b80/crates/opencpu-wasm
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/3053101/crates/opencpu-wasm
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/477cd89/crates/opencpu-wasm
