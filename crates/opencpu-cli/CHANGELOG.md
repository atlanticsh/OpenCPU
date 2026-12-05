# Changelog

All notable changes to `opencpu-cli` (the `opencpu` command) are documented
here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Versions mark
the commits where each stage was complete; the crate is not published to
crates.io yet (`publish = false`).

## [Unreleased]

## [0.5.0] - 2026-12-05

### Added

- `opencpu image -o FILE.img ARCHIVE.tar`: turns a tar archive into an
  image whose files are read when needed (chunks compressed at zstd's
  highest level). `--image` takes either; over an image, `--stats`
  reports how much of it was read.
- `opencpu snapshot --image FILE.img` saves a snapshot that refers to the
  image's unchanged files, and `run --snapshot` needs the same `--image`
  to restore it. Snapshots are written compressed (zstd): Python at its
  prompt is 2.9 MB instead of 48.8 MB.

- `opencpu snapshot -o FILE PROGRAM`: runs PROGRAM on a virtual 80x24
  terminal until it waits for the keyboard (typing the `--type` lines,
  each at a prompt) and saves the system, with a clean environment
  (PATH, HOME, TERM, LANG) so nothing of this machine goes in.
  `opencpu run --snapshot FILE` goes on from it, showing the saved
  screen first. `-e`/`--env KEY=VALUE` sets a variable for either.

- Programs reach the network through this machine's (`HostNet`): TCP
  and UDP, DNS through the machine's resolver at 10.0.2.3, and the
  machine itself at 10.0.2.2. While the guest waits, the CLI sleeps on
  its sockets as well as on stdin.
- `-p`/`--publish [ADDR:]PORT:GUEST_PORT`: this machine listens on PORT
  (on 127.0.0.1 unless ADDR says otherwise) and passes each connection
  to the guest server on GUEST_PORT, like `docker run -p`.

- The JIT, on by default (feature `jit`): hot code is compiled to
  WebAssembly and run by wasmtime. `--no-jit` interprets everything,
  `--jit-threshold N` sets how many runs make a block hot, and `--stats`
  reports compiled blocks.
- `--strace` names `sigaltstack`, `rt_sigpending`, `rt_sigqueueinfo`,
  `rt_tgsigqueueinfo`, `flock`, `fallocate`, `riscv_flush_icache` and the
  socket calls (`socket`, `bind`, `listen`, `accept4`, `connect`,
  `sendmsg`, `recvmsg`…).

## [0.4.1] - 2026-12-04

### Added

- `--strace` names the event, timer and socket system calls (`epoll_*`,
  `eventfd2`, `timerfd_*`, `signalfd4`, `pselect6`, timers,
  `rt_sigtimedwait`, `socketpair`, `sendto`, `recvfrom`…).

## [0.4.0] - 2026-12-03

### Added

- `--strace` names `mremap`, `msync` and `madvise`.

### Changed

- License: AGPL-3.0-only, also offered under a commercial license (was
  MIT).

## [0.3.1] - 2026-12-03

### Added

- More system call names in `--strace`, and a usage text that explains
  `--image` and dynamically linked programs.

## [0.3.0] - 2026-12-03

### Added

- Non-blocking terminal input, so Ctrl-C reaches a running child while the
  shell waits for it.
- The CLI sleeps while every guest process waits, until input arrives or a
  guest timer is due, instead of spinning.

## [0.2.0] - 2026-12-03

### Added

- `--image FILE.tar` fills the guest file system from a tar archive (the
  program may then be a path inside it), and `--cwd DIR` starts in a
  directory of it.
- `--stats` prints the instructions and blocks run and the speed at exit.
- On a terminal, raw mode, so the guest's line discipline handles editing
  and Ctrl-C.

## [0.1.0] - 2026-12-02

The first version.

### Added

- `opencpu run [--strace] PROGRAM [ARGS...]`: runs a static RISC-V Linux
  executable in user mode; `--strace` prints its system calls to stderr.

[Unreleased]: https://github.com/atlanticsh/OpenCPU/commits/main/crates/opencpu-cli
[0.5.0]: https://github.com/atlanticsh/OpenCPU/tree/v0.8.0/crates/opencpu-cli
[0.4.1]: https://github.com/atlanticsh/OpenCPU/tree/528b2a6/crates/opencpu-cli
[0.4.0]: https://github.com/atlanticsh/OpenCPU/tree/7d02ef4/crates/opencpu-cli
[0.3.1]: https://github.com/atlanticsh/OpenCPU/tree/5824fb5/crates/opencpu-cli
[0.3.0]: https://github.com/atlanticsh/OpenCPU/tree/f2b5b80/crates/opencpu-cli
[0.2.0]: https://github.com/atlanticsh/OpenCPU/tree/3053101/crates/opencpu-cli
[0.1.0]: https://github.com/atlanticsh/OpenCPU/tree/477cd89/crates/opencpu-cli
