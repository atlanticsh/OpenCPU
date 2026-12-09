# OpenCPU vision

> The direction of OpenCPU, the engine (December 2026). Items listed under
> **Open questions** are still undecided.

## In one sentence

**OpenCPU is open infrastructure written in Rust for translating machine code
from one CPU to another, with WebAssembly as a first-class target.**

On top of the translation core, OpenCPU runs Linux programs: **user mode**
answers a program's system calls itself, with no kernel, so real Linux
binaries (Alpine's riscv64 packages) run unmodified in a browser or a
command line; **system mode** (not started) will boot a whole Linux
machine.

## Why

Running unmodified Linux software inside a browser, at acceptable speed
and with the browser's sandbox as isolation, lets work that today needs a
server (playgrounds, teaching, sandboxes, development tools) run on the
user's own device. OpenCPU is the engine that makes it possible; products
built on it, such as Atlantic's runtime and its `opencpu` SDK, carry their
own names and terms.

## The layers

```
┌──────────────────────────────────────────────────────────────────────────┐
│ What is built on it: runtimes, products, tools                           │
│ (Atlantic's runtime and SDK among them)                                  │
└────────────────────┬──────────────────────────────────┬──────────────────┘
                     │                                  │
┌────────────────────┴──────────────┐  ┌────────────────┴──────────────────┐
│ User mode (opencpu-user)          │  │ System mode (opencpu-system)      │
│ ELF loader · syscall layer        │  │ Privileged CPU · soft-MMU         │
│ Virtual FS · process snapshots    │  │ Devices · machine snapshots       │
└────────────────────┬──────────────┘  └────────────────┬──────────────────┘
                     └────────────────┬─────────────────┘
┌─────────────────────────────────────┴────────────────────────────────────┐
│ Runtime (opencpu-runtime)                                                │
│ Dispatcher · block cache · guest memory interface                        │
└─────────────────────────────────────┬────────────────────────────────────┘
┌─────────────────────────────────────┴────────────────────────────────────┐
│ Translation core                                                         │
│ Decoders ─► Lifters ─► IR ─► Optimizations ─► Backends                   │
│ (per ISA)   (per ISA)  (shared)               Wasm · Cranelift ·         │
│                                              interpreter                 │
└──────────────────────────────────────────────────────────────────────────┘
```

**OpenCPU** includes the entire translation core, from the decoder onward, and
the generic runtime. The **IR** is the most valuable part because it lets us
add ISAs and hosts with N frontends and M backends in place of N×M translators.

### Proposed crates (crates.io)

| Crate | Contents |
|---|---|
| `opencpu` | Facade that reexports the other crates and serves as the documentation entry point |
| `opencpu-ir` | IR types, operations and terminators, with a stable specification |
| `opencpu-decode-riscv`, `-aarch64`, `-x86` | Bytes → structured instruction and a disassembler |
| `opencpu-lift-riscv`, `-aarch64`, `-x86` | Instruction → IR |
| `opencpu-opt` | IR passes for dead flags, constants and redundant registers |
| `opencpu-interp` | IR interpreter for correctness checks and fallback |
| `opencpu-backend-wasm` | IR → WebAssembly modules (primary target) |
| `opencpu-backend-cranelift` | IR → native code (x86-64, ARM64 and RISC-V hosts) |
| `opencpu-runtime` | Dispatcher, block cache and guest memory interface shared by both modes |
| `opencpu-user` | User mode with an ELF loader, Linux syscall layer and process snapshots |
| `opencpu-system` | System mode with a privileged CPU, soft-MMU, devices and machine snapshots |

All the names above exist in the workspace (`crates/`) as `0.0.0` placeholders
ready to publish on crates.io to reserve their names.

### First guest ISA

Use **RISC-V (RV64GC)** to validate the core. Its instruction format is the
simplest, its privileged architecture and `virt` board are the easiest to
emulate, and Debian (since version 13) and Alpine have official riscv64
ports. That gives us real packages before we need x86. AArch64 comes next
because of its large ecosystem, followed by x86-64 because of its complexity.

## Open questions

1. ~~Core license~~. Decided on Apache-2.0 for the core and AGPL-3.0 plus
   commercial licensing for the platforms. Drafting the commercial
   agreement and contributor license agreement with a lawyer is still
   pending. See [LICENSING.md](../LICENSING.md).
2. Which guest ISA should come after RISC-V, and when? AArch64 and x86-64
   are in the [roadmap's backlog](roadmap.md#backlog).
3. When does system mode start, and does it share the runtime crate with
   user mode as planned?

For CPU details that inform the IR design, see the
[CPU requirements](cpu-requirements.md). For the engine's work, see the
[roadmap](roadmap.md).
