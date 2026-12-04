//! Optimization passes over the OpenCPU IR.
//!
//! [`optimize`] rewrites a [`Block`] into an equivalent one with fewer
//! operations, for every backend: the interpreter runs fewer operations, and
//! the JIT has less to compile. Equivalent means the same guest-visible
//! effects: the same registers, memory and exit, and the same state when an
//! operation faults (precise exceptions).
//!
//! The passes, in one forward and one backward sweep:
//!
//! - **Register forwarding.** A read of a guest register that the block
//!   already wrote or read (same bytes, same type) reuses that value.
//! - **Constant folding and simplification.** Operations on constants are
//!   computed with the interpreter's own functions
//!   ([`opencpu_interp::eval`]), so folding cannot change their meaning;
//!   identities such as `x + 0` and `select` on a constant disappear, and a
//!   branch on a constant becomes a jump.
//! - **Dead register writes.** A write that a later write in the block
//!   overwrites is dropped, unless the register is read in between or an
//!   operation in between can fault: the state at a fault must show every
//!   earlier instruction's writes.
//! - **Dead code.** Operations without side effects whose result is unused
//!   are dropped, and values are renumbered.
//!
//! Instructions are kept even when all their operations go, so that guest
//! instruction counts and fault addresses stay the same.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use opencpu_interp::eval;
use opencpu_ir::{BinaryOp, Block, Op, Terminator, Type, Value};

/// Optimizes `block` in place.
pub fn optimize(block: &mut Block) {
    forward(block);
    backward(block);
}

/// What the forward sweep knows about a value.
#[derive(Clone, Copy)]
enum Known {
    /// Nothing: it is itself.
    Opaque,
    /// A constant.
    Const(u128),
    /// The same as an earlier value.
    Alias(Value),
}

/// The forward sweep: forwarding, folding and simplification. Replaced
/// operations become aliases or constants; the backward sweep removes what
/// is left unused.
fn forward(block: &mut Block) {
    let mut known = vec![Known::Opaque; block.values.len()];
    // What each register holds, as far as the block knows: the bytes at
    // `offset` of type `ty` are `value`.
    let mut regs: Vec<Option<(u8, Type, Value)>> = vec![None; block.regs.len()];
    let types = block.values.clone();

    let resolve = |known: &[Known], v: Value| -> Value {
        match known[v.index()] {
            Known::Alias(a) => a,
            _ => v,
        }
    };
    let constant = |known: &[Known], v: Value| -> Option<u128> {
        match known[resolve(known, v).index()] {
            Known::Const(c) => Some(c),
            _ => None,
        }
    };

    for inst in &mut block.insts {
        for stmt in &mut inst.stmts {
            // Operands through their aliases.
            stmt.op = map_args(stmt.op, |v| resolve(&known, v));
            let Some(result) = stmt.result else {
                match stmt.op {
                    Op::WriteReg { reg, offset, value } => {
                        regs[usize::from(reg.0)] = Some((offset, types[value.index()], value));
                    }
                    Op::TrapIf { cond, .. } if constant(&known, cond) == Some(0) => {
                        // Never traps: an effect-free placeholder without a
                        // result, which the backward sweep drops.
                        stmt.op = Op::Const {
                            ty: Type::Bool,
                            bits: 0,
                        };
                    }
                    _ => {}
                }
                continue;
            };
            let ty = types[result.index()];
            let k = match stmt.op {
                Op::Const { bits, .. } => Known::Const(bits),
                Op::ReadReg { reg, offset, ty } => match regs[usize::from(reg.0)] {
                    Some((o, t, v)) if o == offset && t == ty => Known::Alias(v),
                    _ => {
                        regs[usize::from(reg.0)] = Some((offset, ty, result));
                        Known::Opaque
                    }
                },
                Op::Unary { op, arg } => match constant(&known, arg) {
                    Some(x) => Known::Const(eval::unary(op, types[arg.index()], x)),
                    None => Known::Opaque,
                },
                Op::Binary { op, lhs, rhs } => {
                    binary(op, ty, lhs, rhs, |v| constant(&known, v), &types)
                }
                Op::Cmp { cond, lhs, rhs } => {
                    match (constant(&known, lhs), constant(&known, rhs)) {
                        (Some(a), Some(b)) => {
                            Known::Const(u128::from(eval::cmp(cond, types[lhs.index()], a, b)))
                        }
                        _ => Known::Opaque,
                    }
                }
                Op::Select {
                    cond,
                    if_true,
                    if_false,
                } => match constant(&known, cond) {
                    Some(0) => known_of(&known, if_false),
                    Some(_) => known_of(&known, if_true),
                    None if if_true == if_false => known_of(&known, if_true),
                    None => Known::Opaque,
                },
                Op::Convert { op, arg, to } => match constant(&known, arg) {
                    Some(x) => Known::Const(eval::convert(op, types[arg.index()], to, x)),
                    None => Known::Opaque,
                },
                _ => Known::Opaque,
            };
            known[result.index()] = k;
            if let Known::Const(bits) = k {
                stmt.op = Op::Const { ty, bits };
            }
        }
    }

    // A register read the forward sweep replaced is no longer an operation:
    // turn aliased results into nothing by redirecting their uses, which
    // `map_args` already did for later statements; the terminator is next.
    block.terminator = match block.terminator {
        Terminator::Branch {
            cond,
            taken,
            not_taken,
        } => match constant(&known, cond) {
            Some(c) => Terminator::Jump {
                target: if c != 0 { taken } else { not_taken },
                hint: opencpu_ir::JumpHint::None,
            },
            None => Terminator::Branch {
                cond: resolve(&known, cond),
                taken,
                not_taken,
            },
        },
        Terminator::JumpIndirect { target, hint } => match constant(&known, target) {
            Some(t) => Terminator::Jump {
                target: t as u64,
                hint,
            },
            None => Terminator::JumpIndirect {
                target: resolve(&known, target),
                hint,
            },
        },
        other => other,
    };
}

/// What a value is known to be, for a value that copies it.
fn known_of(known: &[Known], v: Value) -> Known {
    match known[v.index()] {
        Known::Opaque => Known::Alias(v),
        k => k,
    }
}

/// Folds or simplifies a binary operation.
fn binary(
    op: BinaryOp,
    ty: Type,
    lhs: Value,
    rhs: Value,
    constant: impl Fn(Value) -> Option<u128>,
    types: &[Type],
) -> Known {
    let (a, b) = (constant(lhs), constant(rhs));
    if let (Some(a), Some(b)) = (a, b) {
        return match eval::binary(op, types[lhs.index()], a, b) {
            Some(r) => Known::Const(r),
            // A division whose precondition fails: left to the backend.
            None => Known::Opaque,
        };
    }
    let same = |v: Value| Known::Alias(v);
    match (op, a, b) {
        // x op 0 = x
        (
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Or
            | BinaryOp::Xor
            | BinaryOp::Shl
            | BinaryOp::UShr
            | BinaryOp::SShr
            | BinaryOp::Rotl
            | BinaryOp::Rotr,
            _,
            Some(0),
        ) => same(lhs),
        // 0 op x = x
        (BinaryOp::Add | BinaryOp::Or | BinaryOp::Xor, Some(0), _) => same(rhs),
        (BinaryOp::Mul, _, Some(1)) => same(lhs),
        (BinaryOp::Mul, Some(1), _) => same(rhs),
        (BinaryOp::And, _, Some(m)) if m == ty.mask() => same(lhs),
        (BinaryOp::And, Some(m), _) if m == ty.mask() => same(rhs),
        (BinaryOp::And | BinaryOp::Mul, _, Some(0))
        | (BinaryOp::And | BinaryOp::Mul, Some(0), _) => Known::Const(0),
        _ => Known::Opaque,
    }
}

/// `op` with each operand replaced by `f(operand)`.
fn map_args(op: Op, mut f: impl FnMut(Value) -> Value) -> Op {
    match op {
        Op::Const { .. } | Op::ReadReg { .. } | Op::Fence(_) => op,
        Op::WriteReg { reg, offset, value } => Op::WriteReg {
            reg,
            offset,
            value: f(value),
        },
        Op::Unary { op, arg } => Op::Unary { op, arg: f(arg) },
        Op::Binary { op, lhs, rhs } => Op::Binary {
            op,
            lhs: f(lhs),
            rhs: f(rhs),
        },
        Op::Cmp { cond, lhs, rhs } => Op::Cmp {
            cond,
            lhs: f(lhs),
            rhs: f(rhs),
        },
        Op::Select {
            cond,
            if_true,
            if_false,
        } => Op::Select {
            cond: f(cond),
            if_true: f(if_true),
            if_false: f(if_false),
        },
        Op::Convert { op, arg, to } => Op::Convert {
            op,
            arg: f(arg),
            to,
        },
        Op::Load { ty, addr, flags } => Op::Load {
            ty,
            addr: f(addr),
            flags,
        },
        Op::Store { addr, value, flags } => Op::Store {
            addr: f(addr),
            value: f(value),
            flags,
        },
        Op::AtomicRmw {
            op,
            ty,
            addr,
            value,
            flags,
            order,
        } => Op::AtomicRmw {
            op,
            ty,
            addr: f(addr),
            value: f(value),
            flags,
            order,
        },
        Op::Float { op, fmt, args, rm } => Op::Float {
            op,
            fmt,
            // Unused operands (beyond the arity) are mapped too: they are
            // valid values of the block.
            args: args.map(&mut f),
            rm: f(rm),
        },
        Op::AtomicCas {
            ty,
            addr,
            expected,
            new,
            flags,
            order,
        } => Op::AtomicCas {
            ty,
            addr: f(addr),
            expected: f(expected),
            new: f(new),
            flags,
            order,
        },
        Op::TrapIf { cond, kind } => Op::TrapIf {
            cond: f(cond),
            kind,
        },
        _ => op,
    }
}

/// Whether an operation can stop the block with a guest fault or trap.
fn may_fault(op: &Op) -> bool {
    matches!(
        op,
        Op::Load { .. }
            | Op::Store { .. }
            | Op::AtomicRmw { .. }
            | Op::AtomicCas { .. }
            | Op::TrapIf { .. }
    )
}

/// Whether an operation does something besides defining its result.
fn has_effect(op: &Op) -> bool {
    may_fault(op) || matches!(op, Op::WriteReg { .. } | Op::Fence(_))
}

/// The backward sweep: dead register writes and dead code, then
/// renumbering.
fn backward(block: &mut Block) {
    let mut live = vec![false; block.values.len()];
    for_each_terminator_arg(&block.terminator, |v| live[v.index()] = true);
    // Per register, the bytes that later writes overwrite before anything
    // reads them or can fault.
    let mut covered: Vec<u16> = vec![0; block.regs.len()];

    for inst in block.insts.iter_mut().rev() {
        let faults = inst.stmts.iter().any(|s| may_fault(&s.op));
        let mut keep = vec![true; inst.stmts.len()];
        for (i, stmt) in inst.stmts.iter().enumerate().rev() {
            let needed = match stmt.op {
                Op::WriteReg { reg, offset, value } => {
                    let r = usize::from(reg.0);
                    let bytes = block.values[value.index()].bytes().unwrap_or(16);
                    let mask = (((1u32 << bytes) - 1) << offset) as u16;
                    if covered[r] & mask == mask {
                        false
                    } else {
                        covered[r] |= mask;
                        true
                    }
                }
                Op::ReadReg { reg, .. } => {
                    let needed = stmt.result.is_some_and(|r| live[r.index()]);
                    if needed {
                        covered[usize::from(reg.0)] = 0;
                    }
                    needed
                }
                // A folded `trap_if` (now a constant) and other effect-free
                // operations live only if their result does.
                ref op if !has_effect(op) => stmt.result.is_some_and(|r| live[r.index()]),
                _ => true,
            };
            keep[i] = needed;
            if needed {
                stmt.op.for_each_arg(|v| live[v.index()] = true);
            }
        }
        let mut k = keep.iter();
        inst.stmts.retain(|_| *k.next().unwrap());
        if faults {
            // The state at a fault in this instruction must show every
            // earlier instruction's writes.
            covered.fill(0);
        }
    }

    renumber(block);
}

fn for_each_terminator_arg(term: &Terminator, mut f: impl FnMut(Value)) {
    match *term {
        Terminator::Branch { cond, .. } => f(cond),
        Terminator::JumpIndirect { target, .. } => f(target),
        _ => {}
    }
}

/// Numbers the values that are left from 0, in order of definition.
fn renumber(block: &mut Block) {
    let mut new_of = vec![Value(u32::MAX); block.values.len()];
    let mut types = Vec::new();
    for stmt in block.insts.iter_mut().flat_map(|i| i.stmts.iter_mut()) {
        stmt.op = map_args(stmt.op, |v| new_of[v.index()]);
        if let Some(r) = stmt.result {
            new_of[r.index()] = Value(types.len() as u32);
            types.push(block.values[r.index()]);
            stmt.result = Some(new_of[r.index()]);
        }
    }
    block.terminator = match block.terminator {
        Terminator::Branch {
            cond,
            taken,
            not_taken,
        } => Terminator::Branch {
            cond: new_of[cond.index()],
            taken,
            not_taken,
        },
        Terminator::JumpIndirect { target, hint } => Terminator::JumpIndirect {
            target: new_of[target.index()],
            hint,
        },
        other => other,
    };
    block.values = types;
}

#[cfg(test)]
mod tests;
