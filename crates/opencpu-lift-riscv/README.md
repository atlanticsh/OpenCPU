# opencpu-lift-riscv

Lifter from RISC-V instructions to the [OpenCPU](https://github.com/atlanticsh/OpenCPU)
IR. `lift_block` decodes guest code at an address and translates it into one
IR block, ending at a jump, branch, `ecall`, `ebreak`, `fence.i`, an
undecodable instruction or the instruction limit.

- **Supported ISA:** RV64I and Zifencei, user mode.
- `x0` is resolved here: reads become the constant 0, writes are dropped.
- Calls and returns are marked with jump hints for return-address prediction.
- `no_std`, no `unsafe`; builds for `wasm32-unknown-unknown`.

## Testing

- **Unit tests** check the IR produced for known instructions.
- **Reference model** (`tests/reference.rs`): 200,000 random instructions with
  random registers and memory, run through the lifter and the IR interpreter
  and through an independent RV64I model; registers, memory and control flow
  must match. `OPENCPU_DIFF_CASES` changes the count.
- **Programs** (`tests/programs/`): static RV64I Linux executables (Fibonacci,
  recursive factorial, bubble sort, bit and sub-word operations) run end to
  end with a minimal `write`/`exit` runtime. Their output must match
  qemu-riscv64's, recorded by `tests/programs/build.sh`.
