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

## Status

Early design. The crates are empty placeholders. See:

- [docs/visao.md](docs/visao.md): project vision, layers, products and roadmap (Portuguese)
- [docs/requisitos-cpu.md](docs/requisitos-cpu.md): what a CPU requires from the IR (Portuguese)

## License

MIT. See [LICENSE](LICENSE).
