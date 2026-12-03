//! The OpenCPU intermediate representation.
//!
//! Lifters translate guest instructions into this IR; backends (WebAssembly,
//! Cranelift, the interpreter) translate it into something that runs. It is
//! the point where every guest architecture and every host meet, so its
//! semantics is defined independently of both.
//!
//! # Model
//!
//! - A [`Block`] is a straight-line run of guest instructions with one entry
//!   and one [`Terminator`]. There is no control flow inside a block:
//!   conditional results use [`Op::Select`], conditional exceptions
//!   [`Op::TrapIf`].
//! - Each guest instruction is a [`GuestInst`] holding its [`Stmt`]s, so that
//!   backends can make faults precise.
//! - [`Value`]s are typed temporaries, defined once inside a block (SSA within
//!   the block). State that lives across blocks is in guest registers
//!   ([`Op::ReadReg`], [`Op::WriteReg`]) and guest memory ([`Op::Load`],
//!   [`Op::Store`]).
//! - Guest registers are described by a [`RegInfo`] table supplied by the
//!   guest. The program counter is not a register: guest addresses are
//!   constants, and terminators name the next one.
//! - Addresses are guest addresses (`i64`). Translating them to host memory
//!   (base + offset, or a software MMU) is the backend's and runtime's job.
//!
//! Floating point is [`Op::Float`]: IEEE 754 operations on bit patterns,
//! with explicit rounding modes and exception flags.
//!
//! Planned additions, as the guests that need them arrive:
//! vectors, flags with lazy evaluation, and helper calls. LR/SC is expressed
//! with [`Op::AtomicCas`] by the lifter.
//!
//! The crate is `no_std` (it uses `alloc`) and has no dependencies.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod block;
mod builder;
mod display;
mod op;
mod types;
mod validate;

pub use block::{Block, GuestInst, RegId, RegInfo, Stmt, Value};
pub use builder::BlockBuilder;
pub use op::{
    AtomicRmwOp, BinaryOp, ConvertOp, Endian, ExitReason, FenceKind, FloatFlags, FloatFormat,
    FloatOp, IntCC, JumpHint, MemFlags, MemOrder, Op, RoundingMode, Terminator, TrapKind, UnaryOp,
};
pub use types::Type;
pub use validate::{ErrorKind, ValidateError};

#[cfg(test)]
mod tests;
