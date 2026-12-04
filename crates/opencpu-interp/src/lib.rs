//! Reference interpreter for the OpenCPU IR.
//!
//! It runs a [`Block`] directly, without compiling it. It is the first
//! execution tier (code that runs only a few times is not worth compiling)
//! and the reference that the Wasm and Cranelift backends are tested against,
//! so it favors clarity over speed.
//!
//! - Guest registers live in a [`RegFile`] laid out from the guest's
//!   [`RegInfo`] table.
//! - Guest memory is anything that implements [`Memory`]; [`FlatMemory`] is a
//!   simple contiguous implementation.
//! - Faults are precise: when an operation faults or traps, register writes
//!   made earlier by the same guest instruction are undone. Stores are not
//!   undone, so a guest instruction must not store before an operation that
//!   can fault (true of RISC-V, which has one memory access per instruction).
//! - Fences do nothing and atomics are plain read-modify-write sequences:
//!   the interpreter runs one guest thread at a time.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod eval;
pub mod float;
mod memory;
mod regs;

use core::fmt;

use alloc::vec::Vec;
use opencpu_ir::{Block, ExitReason, Op, Stmt, Terminator, TrapKind, Value};

pub use memory::{FlatMemory, Memory, MemoryFault};
pub use regs::RegFile;

/// How a block finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockExit {
    /// Continue at this guest address.
    Jump(u64),
    /// The block asked the runtime to act (system call, breakpoint…).
    Exit {
        reason: ExitReason,
        pc: u64,
        next_pc: u64,
    },
    /// A guest exception at the instruction at `pc`.
    Trap { kind: TrapKind, pc: u64 },
    /// A memory access of the instruction at `pc` faulted at `addr`.
    MemoryFault { pc: u64, addr: u64, write: bool },
}

/// The block broke an IR rule the interpreter cannot recover from. This is a
/// bug in whatever produced the block, not a guest error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterpError {
    /// A division by zero or a signed `MIN / -1`, which the IR leaves to the
    /// lifter to rule out.
    DivisionPrecondition { pc: u64 },
    /// The register file does not match the block's register table.
    RegisterFileMismatch,
}

impl fmt::Display for InterpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InterpError::DivisionPrecondition { pc } => {
                write!(f, "division precondition violated at {pc:#x}")
            }
            InterpError::RegisterFileMismatch => {
                f.write_str("register file does not match the block's register table")
            }
        }
    }
}

impl core::error::Error for InterpError {}

/// Runs blocks. Holds scratch buffers so that running many blocks does not
/// allocate for each one.
#[derive(Debug, Default)]
pub struct Interpreter {
    values: Vec<u128>,
    undo: Vec<(usize, [u8; 16], u8)>,
}

impl Interpreter {
    pub fn new() -> Interpreter {
        Interpreter::default()
    }

    /// Runs `block` once against `regs` and `mem`.
    pub fn run(
        &mut self,
        block: &Block,
        regs: &mut RegFile,
        mem: &mut dyn Memory,
    ) -> Result<BlockExit, InterpError> {
        if !regs.matches(block.regs) {
            return Err(InterpError::RegisterFileMismatch);
        }
        self.values.clear();
        self.values.resize(block.values.len(), 0);

        for inst in &block.insts {
            self.undo.clear();
            for stmt in &inst.stmts {
                match self.exec(block, stmt, regs, mem, inst.addr)? {
                    None => {}
                    Some(exit) => {
                        // Undo this instruction's register writes, newest first.
                        for (pos, old, len) in self.undo.drain(..).rev() {
                            regs.bytes_mut()[pos..pos + usize::from(len)]
                                .copy_from_slice(&old[..usize::from(len)]);
                        }
                        return Ok(exit);
                    }
                }
            }
        }

        let value = |v: Value| self.values[v.index()];
        Ok(match block.terminator {
            Terminator::Jump { target, .. } => BlockExit::Jump(target),
            Terminator::Branch {
                cond,
                taken,
                not_taken,
            } => BlockExit::Jump(if value(cond) != 0 { taken } else { not_taken }),
            Terminator::JumpIndirect { target, .. } => BlockExit::Jump(value(target) as u64),
            Terminator::Exit {
                reason,
                pc,
                next_pc,
            } => BlockExit::Exit {
                reason,
                pc,
                next_pc,
            },
            Terminator::Trap { kind, pc } => BlockExit::Trap { kind, pc },
            _ => unreachable!("unknown terminator"),
        })
    }

    /// Executes one statement. Returns `Some` if the block must stop here.
    fn exec(
        &mut self,
        block: &Block,
        stmt: &Stmt,
        regs: &mut RegFile,
        mem: &mut dyn Memory,
        pc: u64,
    ) -> Result<Option<BlockExit>, InterpError> {
        let v = |values: &[u128], x: Value| values[x.index()];
        let ty = |x: Value| block.value_type(x);
        let result = match stmt.op {
            Op::Const { bits, .. } => bits,
            Op::ReadReg { reg, offset, ty } => regs.read(reg, offset, ty),
            Op::WriteReg { reg, offset, value } => {
                let (pos, len) = regs.span(reg, offset, ty(value));
                let mut old = [0u8; 16];
                old[..len].copy_from_slice(&regs.bytes()[pos..pos + len]);
                self.undo.push((pos, old, len as u8));
                regs.write(reg, offset, ty(value), v(&self.values, value));
                return Ok(None);
            }
            Op::Unary { op, arg } => eval::unary(op, ty(arg), v(&self.values, arg)),
            Op::Binary { op, lhs, rhs } => {
                eval::binary(op, ty(lhs), v(&self.values, lhs), v(&self.values, rhs))
                    .ok_or(InterpError::DivisionPrecondition { pc })?
            }
            Op::Cmp { cond, lhs, rhs } => {
                eval::cmp(cond, ty(lhs), v(&self.values, lhs), v(&self.values, rhs)).into()
            }
            Op::Select {
                cond,
                if_true,
                if_false,
            } => {
                if v(&self.values, cond) != 0 {
                    v(&self.values, if_true)
                } else {
                    v(&self.values, if_false)
                }
            }
            Op::Convert { op, arg, to } => eval::convert(op, ty(arg), to, v(&self.values, arg)),
            Op::Load { ty, addr, flags } => {
                let addr = v(&self.values, addr) as u64;
                match memory::load(mem, addr, ty, flags) {
                    Ok(x) => x,
                    Err(MemoryFault) => {
                        return Ok(Some(BlockExit::MemoryFault {
                            pc,
                            addr,
                            write: false,
                        }));
                    }
                }
            }
            Op::Store { addr, value, flags } => {
                let addr = v(&self.values, addr) as u64;
                let data = v(&self.values, value);
                return Ok(match memory::store(mem, addr, ty(value), data, flags) {
                    Ok(()) => None,
                    Err(MemoryFault) => Some(BlockExit::MemoryFault {
                        pc,
                        addr,
                        write: true,
                    }),
                });
            }
            Op::Fence(_) => return Ok(None),
            Op::Float {
                op, fmt, args, rm, ..
            } => {
                let vals = [
                    v(&self.values, args[0]),
                    v(&self.values, args[1]),
                    v(&self.values, args[2]),
                ];
                float::eval(op, fmt, vals, v(&self.values, rm) as u8)
            }
            Op::AtomicRmw {
                op,
                ty,
                addr,
                value,
                flags,
                ..
            } => {
                // One guest thread at a time: a load and a store are atomic.
                let addr = v(&self.values, addr) as u64;
                let fault = Some(BlockExit::MemoryFault {
                    pc,
                    addr,
                    write: true,
                });
                let Ok(old) = memory::load(mem, addr, ty, flags) else {
                    return Ok(fault);
                };
                let new = eval::atomic_rmw(op, ty, old, v(&self.values, value));
                if memory::store(mem, addr, ty, new, flags).is_err() {
                    return Ok(fault);
                }
                old
            }
            Op::AtomicCas {
                ty,
                addr,
                expected,
                new,
                flags,
                ..
            } => {
                let addr = v(&self.values, addr) as u64;
                let fault = Some(BlockExit::MemoryFault {
                    pc,
                    addr,
                    write: true,
                });
                let Ok(old) = memory::load(mem, addr, ty, flags) else {
                    return Ok(fault);
                };
                if old == v(&self.values, expected)
                    && memory::store(mem, addr, ty, v(&self.values, new), flags).is_err()
                {
                    return Ok(fault);
                }
                old
            }
            Op::TrapIf { cond, kind } => {
                return Ok((v(&self.values, cond) != 0).then_some(BlockExit::Trap { kind, pc }));
            }
            _ => unreachable!("unknown operation"),
        };
        if let Some(r) = stmt.result {
            self.values[r.index()] = result;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
