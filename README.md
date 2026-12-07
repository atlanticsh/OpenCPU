# OpenCPU

An open, modular CPU translation toolkit written in Rust, with WebAssembly as a
first-class target.

OpenCPU decodes machine code from one CPU architecture, lifts it into a common
intermediate representation (IR), and compiles that IR for another platform:
WebAssembly for the browser and Node, or native code through Cranelift.

```
RISC-V ─┐                                         ┌─► WebAssembly (browser, Node, WASI)
AArch64 ┼─► decoders ─► lifters ─► IR ─► backends ┼─► native code (Cranelift)
x86-64 ─┘                                         └─► IR interpreter
```

OpenCPU is the translation core only. Products built on it, such as browser
runtimes for playgrounds, teaching and sandboxes, ship under their own names.

## Crates

| Crate | Purpose |
|---|---|
| `opencpu` | Facade crate |
| `opencpu-ir` | The intermediate representation |
| `opencpu-decode-{riscv,aarch64,x86}` | Instruction decoders and disassemblers |
| `opencpu-lift-{riscv,aarch64,x86}` | Lifters from instructions to the IR |
| `opencpu-opt` | IR optimization passes |
| `opencpu-interp` | Reference IR interpreter |
| `opencpu-backend-wasm` | IR to WebAssembly |
| `opencpu-backend-cranelift` | IR to native code via Cranelift |
| `opencpu-runtime` | Dispatcher, translation cache, guest memory interface (shared by both modes) |
| `opencpu-user` | User mode: ELF loader, Linux syscall layer, process snapshots |
| `opencpu-system` | System mode: privileged CPU, soft-MMU, devices, full-machine snapshots |
| `opencpu-cli` | The `opencpu` command-line tool (not published) |
| `opencpu-wasm` | JavaScript bindings for the browser (not published) |

## Status

Early development. The RISC-V path works end to end: RV64GC user-mode
programs run through the decoder, lifter, IR and interpreter: static musl C
programs, BusyBox's shell with pipes, processes and signals, and Alpine's
dynamically linked `python3`. The official riscv-tests suites `rv64ui`, `rv64um`,
`rv64ua`, `rv64uf`, `rv64ud` and `rv64uc` pass.
Hot code is compiled to WebAssembly (`opencpu-backend-wasm`) and run by
wasmtime in the CLI or by the browser's engine: integer code runs within 3×
of qemu-riscv64 (see [bench](bench/README.md)). The Cranelift backend is not
written yet.

Run a RISC-V Linux executable:

```sh
cargo run --release -p opencpu-cli -- run program.elf [args...]
```

Add `--strace` before the program to see its system calls, and
`--image root.tar` to give it a file system from a tar archive (the program
can then be a path inside it, like `/bin/busybox`).

Run them in the browser: [examples/hello](examples/hello) compiles OpenCPU to
WebAssembly and, in a Web Worker with an xterm.js terminal, boots Alpine's
shell and Python from images of OpenCPU's registry or runs RISC-V C
programs (`cd examples/hello && bun install && bun run dev`).

## Documentation

- [Project vision](docs/vision.md)
- [CPU requirements for the IR](docs/cpu-requirements.md)
- [Roadmap to beta 1.0](docs/beta-roadmap.md) and its
  [work breakdown](docs/roadmap.md)

## License

- **Core** (IR, decoders, lifters, optimizer, interpreter, backends):
  [Apache-2.0](LICENSE-APACHE).
- **Platforms** (`opencpu-runtime`, `opencpu-user`, `opencpu-system`,
  `opencpu-wasm`, `opencpu-cli`): [AGPL-3.0-only](LICENSE-AGPL), or a
  commercial license from Atlantic.

See [LICENSING.md](LICENSING.md) for details and [CONTRIBUTING.md](CONTRIBUTING.md)
for the contributor license agreement.
