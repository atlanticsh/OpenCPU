# opencpu-decode-riscv

RISC-V instruction decoder and disassembler, part of
[OpenCPU](https://github.com/atlanticsh/OpenCPU).

It turns machine code into a structured `Inst` and back into assembly text. It
describes what an instruction is, not what it does: semantics live in the
lifter.

- **Supported ISA:** RV64I and Zifencei. Compressed instructions (C) are
  reported as `DecodeError::Compressed`; other extensions as `DecodeError::Illegal`.
- `no_std`, no dependencies, no `unsafe`; builds for `wasm32-unknown-unknown`.
- Disassembly matches `llvm-mc --disassemble -M no-aliases`.

```rust
use opencpu_decode_riscv::{decode, Inst, OpImmOp, Reg};

// addi a0, a0, -1
let (inst, len) = decode(&[0x13, 0x05, 0xf5, 0xff]).unwrap();
assert_eq!(len, 4);
assert_eq!(inst, Inst::OpImm { op: OpImmOp::Addi, rd: Reg::A0, rs1: Reg::A0, imm: -1 });
assert_eq!(inst.to_string(), "addi a0, a0, -1");
```

## Testing

`cargo test` runs unit tests and a differential test against LLVM: 200,000
pseudo-random words go through both this decoder and `llvm-mc`, which must
agree on validity and on the text. The test is skipped when `llvm-mc` is not
installed, unless `OPENCPU_REQUIRE_LLVM_MC` is set. `OPENCPU_DIFF_WORDS` changes
the number of words.

Where the RISC-V specification and LLVM differ, this decoder follows the
specification: reserved fields of `fence` and `fence.i` are ignored, and `ori`
with `rd = x0` decodes as the HINT it is. LLVM rejects both.
