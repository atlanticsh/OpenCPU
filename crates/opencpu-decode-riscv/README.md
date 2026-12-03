# opencpu-decode-riscv

RISC-V instruction decoder and disassembler, part of
[OpenCPU](https://github.com/atlanticsh/OpenCPU).

It turns machine code into a structured `Inst` and back into assembly text. It
describes what an instruction is, not what it does: semantics live in the
lifter.

- **Supported ISA:** RV64GC: I, M (multiplication and division), A
  (atomics), F and D (floating point), C (compressed 16-bit instructions),
  Zicsr (CSR access) and Zifencei. Other extensions decode as
  `DecodeError::Illegal`.
- Compressed instructions decode to the base instruction they expand to,
  with length 2 (`c.addi a0, 1` is `addi a0, a0, 1`).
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

`cargo test` runs unit tests and differential tests against LLVM:

- 200,000 pseudo-random 32-bit words go through both this decoder and
  `llvm-mc`, which must agree on validity and on the text (RV64IMAFD + Zicsr +
  Zifencei).
- Every one of the 49,152 compressed parcels is checked: LLVM's expansion of
  it, reassembled as a 32-bit instruction, must equal this decoder's.

The tests are skipped when `llvm-mc` is not
installed, unless `OPENCPU_REQUIRE_LLVM_MC` is set. `OPENCPU_DIFF_WORDS` changes
the number of words.

Where the RISC-V specification and LLVM differ, this decoder follows the
specification: reserved fields of `fence` and `fence.i` are ignored, and `ori`
with `rd = x0` decodes as the HINT it is. LLVM rejects both.
