# opencpu-backend-wasm

The [OpenCPU](https://github.com/atlanticsh/OpenCPU) backend that compiles
IR blocks to WebAssembly. `compile(&blocks, first_slot)` turns a batch of
blocks into one Wasm module with one function per block; `supported(block)`
says whether a block can be compiled (the others stay with the
interpreter).

- Guest registers live in Wasm locals while a block runs.
- Blocks jump to each other with tail calls (`return_call_indirect`)
  through a per-process lookup table, so compiled code runs without coming
  back to the runtime until a system call, a fault, a block that is not
  compiled or the end of the time slice.
- Guest memory accesses and floating point are calls to imported helpers,
  so they mean exactly what they mean in the interpreter.
- Faults are precise: an instruction that can fault keeps its register
  writes aside until it completes.

The crate documentation describes the ABI (the state memory layout, the
exit record, the lookup table and the helpers). It is `no_std` and has no
dependencies besides the IR: the module encoder is part of it.

Tested against the interpreter: random lifted blocks, raw and optimized,
compiled and run under wasmtime with helpers over a test memory, must leave
the same registers, memory and exit (`tests/differential.rs`,
`OPENCPU_JIT_CASES` for more cases).

Licensed under Apache-2.0.
