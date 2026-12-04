# opencpu-opt

Optimization passes over the [OpenCPU](https://github.com/atlanticsh/OpenCPU)
IR. `optimize(&mut block)` rewrites a block into an equivalent one with
fewer operations, for every backend:

- **Register forwarding**: a read of a guest register the block already
  wrote or read reuses that value.
- **Constant folding and simplification**, with the interpreter's own
  evaluation functions (`opencpu_interp::eval`), so folding cannot change
  an operation's meaning; a branch on a constant becomes a jump.
- **Dead register writes**: a write overwritten later in the block goes,
  unless the register is read in between or an operation in between can
  fault (the state at a fault must show every earlier instruction).
- **Dead code** elimination and renumbering.

On the RISC-V `cpu` benchmark's hash loop, 39 operations become 26; the
interpreter runs 1.3× faster on `cpu` and `fp`.

Equivalence is tested, not assumed: 20,000 random lifted blocks (faulting
loads and stores, floating point, CSRs, compressed instructions) run raw and
optimized from the same random state must leave the same registers, memory
and exit, and the lifter's riscv-tests and differential tests run every
block both ways.

Licensed under Apache-2.0.
