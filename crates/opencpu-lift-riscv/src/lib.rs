//! Lifter from RISC-V instructions to the OpenCPU IR.
//!
//! [`lift_block`] decodes guest instructions starting at an address and
//! translates them into one [`Block`], until an instruction that ends a block
//! (jump, branch, `ecall`, `ebreak`, `fence.i`), an undecodable instruction, or
//! the instruction limit.
//!
//! Supported ISA: RV64I, C (without floating-point loads and stores) and
//! Zifencei, in user mode.
//!
//! Guest registers are the IR registers `RegId(0)` to `RegId(31)` of
//! [`REGS`], 8 bytes each. `x0` is in the table so that indices match, but the
//! lifter never reads it (it is the constant 0) or writes it (writes are
//! dropped).
//!
//! With the C extension every jump target is 2-byte aligned (`jal` offsets are
//! even and `jalr` clears bit 0), so instruction-address-misaligned
//! exceptions cannot happen. Misaligned memory accesses are performed as the
//! guest
//! asks, as Linux does for user programs.

#![no_std]
#![forbid(unsafe_code)]

use opencpu_decode_riscv::{
    BranchOp, DecodeError, FenceSet, Inst, LoadOp, Op32Op, OpImm32Op, OpImmOp, OpOp, Reg, StoreOp,
    decode,
};
use opencpu_ir::{
    BinaryOp, Block, BlockBuilder, ExitReason, FenceKind, IntCC, JumpHint, MemFlags, RegId,
    RegInfo, Terminator, TrapKind, Type, Value,
};

/// The RV64 integer register file: `x0`…`x31`, by ABI name, 8 bytes each.
pub static REGS: [RegInfo; 32] = {
    let names = [
        "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4",
        "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4",
        "t5", "t6",
    ];
    let mut regs = [RegInfo { name: "", size: 8 }; 32];
    let mut i = 0;
    while i < 32 {
        regs[i].name = names[i];
        i += 1;
    }
    regs
};

/// The IR register of a guest integer register.
pub const fn reg_id(reg: Reg) -> RegId {
    RegId(reg.index() as u16)
}

/// Default limit on guest instructions per block.
pub const DEFAULT_MAX_INSTS: usize = 64;

/// Translates the guest code at `pc` into a block of at most `max_insts`
/// instructions (at least 1).
///
/// `fetch` reads the 16-bit parcel at a guest address, or returns `None` if
/// the address cannot be fetched from (unmapped, not executable).
///
/// When decoding fails on the block's first instruction, the block is a
/// single trap (`illegal_instruction` or `fetch_fault`) at `pc`. When it fails
/// later, the block ends just before that instruction, so that the trap is
/// raised precisely by the next block.
pub fn lift_block(pc: u64, max_insts: usize, mut fetch: impl FnMut(u64) -> Option<u16>) -> Block {
    let mut b = BlockBuilder::new(&REGS, pc);
    let mut addr = pc;
    for _ in 0..max_insts.max(1) {
        let (inst, len) = match fetch_inst(addr, &mut fetch) {
            Ok(found) => found,
            Err(kind) if b.is_empty() => return b.finish(Terminator::Trap { kind, pc: addr }),
            Err(_) => break,
        };
        b.begin_inst(addr, len);
        let next = addr.wrapping_add(u64::from(len));
        if let Some(term) = lift_inst(&mut b, addr, len, inst) {
            return b.finish(term);
        }
        addr = next;
    }
    b.finish(Terminator::Jump {
        target: addr,
        hint: JumpHint::None,
    })
}

fn fetch_inst(
    addr: u64,
    fetch: &mut impl FnMut(u64) -> Option<u16>,
) -> Result<(Inst, u8), TrapKind> {
    let lo = fetch(addr).ok_or(TrapKind::FetchFault)?;
    let mut bytes = [0u8; 4];
    bytes[..2].copy_from_slice(&lo.to_le_bytes());
    let available = if lo & 0b11 == 0b11 {
        let hi = fetch(addr.wrapping_add(2)).ok_or(TrapKind::FetchFault)?;
        bytes[2..].copy_from_slice(&hi.to_le_bytes());
        4
    } else {
        2
    };
    match decode(&bytes[..available]) {
        Ok((inst, len)) => Ok((inst, len as u8)),
        Err(DecodeError::Truncated { .. }) => Err(TrapKind::FetchFault),
        Err(_) => Err(TrapKind::IllegalInstruction),
    }
}

/// Reads a guest register as `i64`; `x0` is the constant 0.
fn read(b: &mut BlockBuilder, reg: Reg) -> Value {
    if reg.is_zero() {
        b.iconst(Type::I64, 0)
    } else {
        b.read_reg(reg_id(reg), Type::I64)
    }
}

/// Writes an `i64` to a guest register; writes to `x0` are dropped.
fn write(b: &mut BlockBuilder, reg: Reg, value: Value) {
    if !reg.is_zero() {
        b.write_reg(reg_id(reg), value);
    }
}

/// `true` for the link registers `ra` and `t0`, which the RISC-V calling
/// convention (and return-address prediction) uses for calls and returns.
fn is_link(reg: Reg) -> bool {
    reg == Reg::RA || reg == Reg::T0
}

/// Lifts one instruction of `len` bytes. Returns the terminator if it ends
/// the block.
fn lift_inst(b: &mut BlockBuilder, pc: u64, len: u8, inst: Inst) -> Option<Terminator> {
    let next = pc.wrapping_add(u64::from(len));
    match inst {
        Inst::Lui { rd, imm } => {
            let v = b.iconst(Type::I64, imm.into());
            write(b, rd, v);
        }
        Inst::Auipc { rd, imm } => {
            let v = b.iconst(Type::I64, pc.wrapping_add_signed(imm.into()) as i64);
            write(b, rd, v);
        }
        Inst::Jal { rd, offset } => {
            let link = b.iconst(Type::I64, next as i64);
            write(b, rd, link);
            let hint = if is_link(rd) {
                JumpHint::Call
            } else {
                JumpHint::None
            };
            return Some(Terminator::Jump {
                target: pc.wrapping_add_signed(offset.into()),
                hint,
            });
        }
        Inst::Jalr { rd, rs1, offset } => {
            // The target is computed before rd is written: rd may be rs1.
            let base = read(b, rs1);
            let off = b.iconst(Type::I64, offset.into());
            let sum = b.binary(BinaryOp::Add, base, off);
            let mask = b.iconst(Type::I64, !1);
            let target = b.binary(BinaryOp::And, sum, mask);
            let link = b.iconst(Type::I64, next as i64);
            write(b, rd, link);
            let hint = match (is_link(rd), is_link(rs1)) {
                (true, _) => JumpHint::Call,
                (false, true) => JumpHint::Return,
                (false, false) => JumpHint::None,
            };
            return Some(Terminator::JumpIndirect { target, hint });
        }
        Inst::Branch {
            op,
            rs1,
            rs2,
            offset,
        } => {
            let cc = match op {
                BranchOp::Beq => IntCC::Eq,
                BranchOp::Bne => IntCC::Ne,
                BranchOp::Blt => IntCC::SLt,
                BranchOp::Bge => IntCC::SGe,
                BranchOp::Bltu => IntCC::ULt,
                BranchOp::Bgeu => IntCC::UGe,
            };
            let a = read(b, rs1);
            let c = read(b, rs2);
            let cond = b.cmp(cc, a, c);
            return Some(Terminator::Branch {
                cond,
                taken: pc.wrapping_add_signed(offset.into()),
                not_taken: next,
            });
        }
        Inst::Load {
            op,
            rd,
            rs1,
            offset,
        } => {
            let addr = address(b, rs1, offset);
            let ty = Type::int_of_bytes(op.size()).expect("load size");
            // The load happens even when rd is x0: it may fault.
            let raw = b.load(ty, addr, MemFlags::LITTLE);
            let v = match op {
                LoadOp::Ld => raw,
                _ if op.is_signed() => b.sext(raw, Type::I64),
                _ => b.zext(raw, Type::I64),
            };
            write(b, rd, v);
        }
        Inst::Store {
            op,
            rs1,
            rs2,
            offset,
        } => {
            let addr = address(b, rs1, offset);
            let value = read(b, rs2);
            let value = match op {
                StoreOp::Sd => value,
                StoreOp::Sb => b.trunc(value, Type::I8),
                StoreOp::Sh => b.trunc(value, Type::I16),
                StoreOp::Sw => b.trunc(value, Type::I32),
            };
            b.store(addr, value, MemFlags::LITTLE);
        }
        Inst::OpImm { op, rd, rs1, imm } => {
            if rd.is_zero() {
                // HINT space (including `nop`): no architectural effect.
                return None;
            }
            let a = read(b, rs1);
            let c = b.iconst(Type::I64, imm.into());
            let v = match op {
                OpImmOp::Addi => b.binary(BinaryOp::Add, a, c),
                OpImmOp::Slti => set_if(b, IntCC::SLt, a, c),
                OpImmOp::Sltiu => set_if(b, IntCC::ULt, a, c),
                OpImmOp::Xori => b.binary(BinaryOp::Xor, a, c),
                OpImmOp::Ori => b.binary(BinaryOp::Or, a, c),
                OpImmOp::Andi => b.binary(BinaryOp::And, a, c),
                OpImmOp::Slli => b.binary(BinaryOp::Shl, a, c),
                OpImmOp::Srli => b.binary(BinaryOp::UShr, a, c),
                OpImmOp::Srai => b.binary(BinaryOp::SShr, a, c),
            };
            write(b, rd, v);
        }
        Inst::Op { op, rd, rs1, rs2 } => {
            if rd.is_zero() {
                return None;
            }
            let a = read(b, rs1);
            let c = read(b, rs2);
            // 64-bit shifts use the low 6 bits of rs2: the IR's modulo-width rule.
            let v = match op {
                OpOp::Add => b.binary(BinaryOp::Add, a, c),
                OpOp::Sub => b.binary(BinaryOp::Sub, a, c),
                OpOp::Sll => b.binary(BinaryOp::Shl, a, c),
                OpOp::Slt => set_if(b, IntCC::SLt, a, c),
                OpOp::Sltu => set_if(b, IntCC::ULt, a, c),
                OpOp::Xor => b.binary(BinaryOp::Xor, a, c),
                OpOp::Srl => b.binary(BinaryOp::UShr, a, c),
                OpOp::Sra => b.binary(BinaryOp::SShr, a, c),
                OpOp::Or => b.binary(BinaryOp::Or, a, c),
                OpOp::And => b.binary(BinaryOp::And, a, c),
            };
            write(b, rd, v);
        }
        Inst::OpImm32 { op, rd, rs1, imm } => {
            if rd.is_zero() {
                return None;
            }
            let a = read(b, rs1);
            let a = b.trunc(a, Type::I32);
            let c = b.iconst(Type::I32, imm.into());
            let v = match op {
                OpImm32Op::Addiw => b.binary(BinaryOp::Add, a, c),
                OpImm32Op::Slliw => b.binary(BinaryOp::Shl, a, c),
                OpImm32Op::Srliw => b.binary(BinaryOp::UShr, a, c),
                OpImm32Op::Sraiw => b.binary(BinaryOp::SShr, a, c),
            };
            let v = b.sext(v, Type::I64);
            write(b, rd, v);
        }
        Inst::Op32 { op, rd, rs1, rs2 } => {
            if rd.is_zero() {
                return None;
            }
            let a = read(b, rs1);
            let a = b.trunc(a, Type::I32);
            // 32-bit shifts use the low 5 bits of rs2: the IR takes the amount
            // modulo the 32-bit width, so rs2 is used as is.
            let c = read(b, rs2);
            let v = match op {
                Op32Op::Addw | Op32Op::Subw => {
                    let c = b.trunc(c, Type::I32);
                    let op = if op == Op32Op::Addw {
                        BinaryOp::Add
                    } else {
                        BinaryOp::Sub
                    };
                    b.binary(op, a, c)
                }
                Op32Op::Sllw => b.binary(BinaryOp::Shl, a, c),
                Op32Op::Srlw => b.binary(BinaryOp::UShr, a, c),
                Op32Op::Sraw => b.binary(BinaryOp::SShr, a, c),
            };
            let v = b.sext(v, Type::I64);
            write(b, rd, v);
        }
        Inst::Fence { pred, succ } => {
            if let Some(kind) = fence_kind(pred, succ) {
                b.fence(kind);
            }
        }
        Inst::FenceTso => b.fence(FenceKind::AcqRel),
        Inst::FenceI => return Some(exit(ExitReason::SyncInstructionCache, pc, next)),
        Inst::Ecall => return Some(exit(ExitReason::Syscall, pc, next)),
        Inst::Ebreak => return Some(exit(ExitReason::Breakpoint, pc, next)),
    }
    None
}

fn exit(reason: ExitReason, pc: u64, next_pc: u64) -> Terminator {
    Terminator::Exit {
        reason,
        pc,
        next_pc,
    }
}

/// `rs1 + offset`, a guest address.
fn address(b: &mut BlockBuilder, rs1: Reg, offset: i32) -> Value {
    let base = read(b, rs1);
    if offset == 0 {
        return base;
    }
    let off = b.iconst(Type::I64, offset.into());
    b.binary(BinaryOp::Add, base, off)
}

/// 1 if `a cc c`, else 0, as `i64`.
fn set_if(b: &mut BlockBuilder, cc: IntCC, a: Value, c: Value) -> Value {
    let flag = b.cmp(cc, a, c);
    b.zext(flag, Type::I64)
}

/// The weakest IR fence that orders what a RISC-V `fence pred, succ` orders.
/// Device input and output count as reads and writes. An empty set orders
/// nothing (`fence w, 0` is the `pause` hint).
fn fence_kind(pred: FenceSet, succ: FenceSet) -> Option<FenceKind> {
    let reads = |s: FenceSet| s.contains(FenceSet::R) || s.contains(FenceSet::I);
    let writes = |s: FenceSet| s.contains(FenceSet::W) || s.contains(FenceSet::O);
    if pred.is_empty() || succ.is_empty() {
        None
    } else if writes(pred) && reads(succ) {
        Some(FenceKind::SeqCst)
    } else if !writes(pred) {
        Some(FenceKind::Acquire)
    } else {
        Some(FenceKind::Release)
    }
}

#[cfg(test)]
mod tests;
