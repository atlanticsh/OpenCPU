# opencpu-interp

Reference interpreter for the [OpenCPU](https://github.com/atlanticsh/OpenCPU)
IR. It runs IR blocks directly, without compiling them: the first execution
tier, and the reference the Wasm and Cranelift backends are tested against.

- Guest registers live in a `RegFile` laid out from the guest's register table.
- Guest memory is any `Memory` implementation; `FlatMemory` is a simple
  contiguous one.
- Faults are precise: register writes of the faulting guest instruction are
  undone.
- Floating point is computed in software (`rustc_apfloat`, LLVM's APFloat,
  plus an exact square root), so every rounding mode and exception flag is
  exact and results never depend on the host's FPU.
- `no_std` (with `alloc`), no `unsafe`; builds for `wasm32-unknown-unknown`.
  Depends on `rustc_apfloat`.
