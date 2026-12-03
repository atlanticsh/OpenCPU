//! RISC-V instruction decoder and disassembler for OpenCPU.
//!
//! Turns machine code into a structured [`Inst`] and back into assembly text.
//! It only describes *what* an instruction is, not what it does: the semantics
//! live in the lifter (`opencpu-lift-riscv`).
//!
//! Supported ISA: **RV64I**, **M** (multiplication and division), **A**
//! (atomics), **C** (compressed 16-bit instructions, except the floating-point
//! loads and stores) and **Zifencei** (`fence.i`). Other extensions decode as
//! [`DecodeError::Illegal`].
//!
//! Compressed instructions decode to the base instruction they expand to,
//! with length 2: `c.addi a0, 1` is `Inst::OpImm { op: Addi, .. }`, and
//! displays as `addi a0, a0, 1`.
//!
//! ```
//! use opencpu_decode_riscv::{decode, Inst, OpImmOp, Reg};
//!
//! // addi a0, a0, -1
//! let (inst, len) = decode(&[0x13, 0x05, 0xf5, 0xff]).unwrap();
//! assert_eq!(len, 4);
//! assert_eq!(inst, Inst::OpImm { op: OpImmOp::Addi, rd: Reg::A0, rs1: Reg::A0, imm: -1 });
//! assert_eq!(inst.to_string(), "addi a0, a0, -1");
//! ```
//!
//! The crate is `no_std` and has no dependencies.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod compressed;
mod decode;
mod display;
mod inst;
mod reg;

pub use compressed::decode_compressed;
pub use decode::{DecodeError, decode, decode_word, instruction_len};
pub use inst::{
    AmoOp, AmoOrder, AmoWidth, BranchOp, FenceSet, Inst, LoadOp, Op32Op, OpImm32Op, OpImmOp, OpOp,
    StoreOp,
};
pub use reg::Reg;

#[cfg(test)]
mod tests;
