# opencpu-ir

The intermediate representation of [OpenCPU](https://github.com/atlanticsh/OpenCPU):
the point where every guest architecture (through its lifter) and every host
(through its backend) meet.

- **Blocks**: a straight-line run of guest instructions with one entry and one
  terminator (`jump`, `branch`, `jump_indirect`, `exit`, `trap`).
- **Grouped by guest instruction**, so backends can make faults precise.
- **Typed values** (`bool`, `i8`…`i128`), defined once per block. State across
  blocks lives in guest registers and guest memory.
- **Floating point** as IEEE 754 operations on bit patterns, with an
  explicit rounding mode and the exception flags in the result.
- **Fully defined semantics**, independent of guest and host. Guest-specific
  behavior (RISC-V division by zero, x86 partial register writes) is spelled
  out by the lifter with `select`, `trap_if` and width conversions.
- `BlockBuilder` type-checks every operation as the lifter adds it;
  `Block::validate` checks blocks changed by optimization passes.
- A readable text format for logs and tests:

```text
block 0x1000 {
  0x1000 (4):
    v0 = read_reg.i64 sp
    v1 = const.i64 0x8
    v2 = add v0, v1
    v3 = load.i32 v2 le
    v4 = sext.i64 v3
    write_reg a0, v4
  branch v11, 0x1000, 0x100c
}
```

`no_std` (with `alloc`), no dependencies, no `unsafe`; builds for
`wasm32-unknown-unknown`.

Planned, as guests need them: vectors, lazily evaluated flags, helper
calls.
