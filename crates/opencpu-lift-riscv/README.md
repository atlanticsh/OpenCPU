# opencpu-lift-riscv

Lifter from RISC-V instructions to the [OpenCPU](https://github.com/atlanticsh/OpenCPU)
IR. `lift_block` decodes guest code at an address and translates it into one
IR block, ending at a jump, branch, `ecall`, `ebreak`, `fence.i`, an
undecodable instruction or the instruction limit.

- **Supported ISA:** RV64I, M, A, C (without floating-point loads and stores)
  and Zifencei, user mode.
- RISC-V division semantics (division by zero, `MIN / -1`) are spelled out
  with `select`; `lr`/`sc` are emulated with compare-and-swap and three
  reservation registers; misaligned atomics raise `misaligned_access`.
- `x0` is resolved here: reads become the constant 0, writes are dropped.
- Calls and returns are marked with jump hints for return-address prediction.
- `no_std`, no `unsafe`; builds for `wasm32-unknown-unknown`.

## Testing

- **Unit tests** check the IR produced for known instructions.
- **Official riscv-tests** (`tests/riscv-tests/`): the `rv64ui`, `rv64um`,
  `rv64ua` and `rv64uc` suites (88 tests), built for Linux user mode, all pass.
- **Reference model** (`tests/reference.rs`): 200,000 random instructions
  (a quarter of them compressed) with
  random registers and memory, run through the lifter and the IR interpreter
  and through an independent RV64I model; registers, memory and control flow
  must match. `OPENCPU_DIFF_CASES` changes the count.
- **Programs** (`tests/programs/`): static RV64IC Linux executables (Fibonacci,
  recursive factorial, bubble sort, bit and sub-word operations) run end to
  end with a minimal `write`/`exit` runtime. Their output must match
  qemu-riscv64's, recorded by `tests/programs/build.sh`.
