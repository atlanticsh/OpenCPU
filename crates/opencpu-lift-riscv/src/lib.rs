//! Lifter from RISC-V instructions to the OpenCPU IR.
//!
//! [`lift_block`] decodes guest instructions starting at an address and
//! translates them into one [`Block`], until an instruction that ends a block
//! (jump, branch, `ecall`, `ebreak`, `fence.i`), an undecodable instruction, or
//! the instruction limit.
//!
//! Supported ISA: RV64GC (I, M, A, F, D, C, Zicsr, Zifencei), in user mode.
//! Floating point follows the RISC-V rules: NaN-boxed single precision,
//! `frm`/`fflags` in [`FCSR`], canonical NaNs.
//!
//! Guest registers are the IR registers `RegId(0)` to `RegId(31)` of
//! [`REGS`], 8 bytes each. `x0` is in the table so that indices match, but the
//! lifter never reads it (it is the constant 0) or writes it (writes are
//! dropped).
//!
//! `lr`/`sc` are emulated with compare-and-swap: `lr` records the address and
//! the value it read in three extra registers ([`RES_VALID`], [`RES_ADDR`],
//! [`RES_VALUE`]), and `sc` succeeds if the reservation is on the same address
//! and memory still holds that value. All-zero registers mean no reservation.
//! Like every LR/SC emulation built on CAS, it cannot see a store that wrote
//! back the same value (the ABA case), which the RISC-V memory model allows
//! an implementation to miss only in the other direction; real programs use
//! LR/SC for compare-and-swap loops, where this is harmless.
//!
//! With the C extension every jump target is 2-byte aligned (`jal` offsets are
//! even and `jalr` clears bit 0), so instruction-address-misaligned
//! exceptions cannot happen. Misaligned loads and stores are performed as the
//! guest asks, as Linux does for user programs; misaligned atomics raise
//! `misaligned_access`, as the A extension requires.

#![no_std]
#![forbid(unsafe_code)]

mod float;

use opencpu_decode_riscv::{
    AmoOp, AmoOrder, AmoWidth, BranchOp, DecodeError, FReg, FenceSet, Inst, LoadOp, Op32Op,
    OpImm32Op, OpImmOp, OpOp, Reg, StoreOp, decode,
};
use opencpu_ir::{
    AtomicRmwOp, BinaryOp, Block, BlockBuilder, Endian, ExitReason, FenceKind, IntCC, JumpHint,
    MemFlags, MemOrder, RegId, RegInfo, Terminator, TrapKind, Type, Value,
};

/// The guest register table: the integer registers `x0`…`x31` (by ABI
/// name), the LR/SC reservation registers, the floating-point registers
/// `f0`…`f31`, `fcsr`, and the `time` and `cycle` counters the runtime
/// keeps up to date. All 8 bytes.
pub static REGS: [RegInfo; 70] = {
    let names = [
        "zero",
        "ra",
        "sp",
        "gp",
        "tp",
        "t0",
        "t1",
        "t2",
        "s0",
        "s1",
        "a0",
        "a1",
        "a2",
        "a3",
        "a4",
        "a5",
        "a6",
        "a7",
        "s2",
        "s3",
        "s4",
        "s5",
        "s6",
        "s7",
        "s8",
        "s9",
        "s10",
        "s11",
        "t3",
        "t4",
        "t5",
        "t6",
        "res_valid",
        "res_addr",
        "res_value",
        "ft0",
        "ft1",
        "ft2",
        "ft3",
        "ft4",
        "ft5",
        "ft6",
        "ft7",
        "fs0",
        "fs1",
        "fa0",
        "fa1",
        "fa2",
        "fa3",
        "fa4",
        "fa5",
        "fa6",
        "fa7",
        "fs2",
        "fs3",
        "fs4",
        "fs5",
        "fs6",
        "fs7",
        "fs8",
        "fs9",
        "fs10",
        "fs11",
        "ft8",
        "ft9",
        "ft10",
        "ft11",
        "fcsr",
        "time",
        "cycle",
    ];
    let mut regs = [RegInfo { name: "", size: 8 }; 70];
    let mut i = 0;
    while i < names.len() {
        regs[i].name = names[i];
        i += 1;
    }
    regs
};

/// Nonzero while an `lr` reservation is held.
pub const RES_VALID: RegId = RegId(32);
/// Address of the `lr` reservation.
pub const RES_ADDR: RegId = RegId(33);
/// Value `lr` read at [`RES_ADDR`].
pub const RES_VALUE: RegId = RegId(34);

/// The first floating-point register, `f0`.
const F0: u16 = 35;
/// `fcsr`: `fflags` in bits 4:0, `frm` in bits 7:5.
pub const FCSR: RegId = RegId(67);
/// The `time` CSR (10 MHz ticks), set by the runtime.
pub const TIME: RegId = RegId(68);
/// The `cycle` and `instret` CSRs, set by the runtime.
pub const CYCLE: RegId = RegId(69);

/// The IR register of a guest floating-point register.
pub const fn freg_id(reg: FReg) -> RegId {
    RegId(F0 + reg.index() as u16)
}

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
pub(crate) fn read(b: &mut BlockBuilder, reg: Reg) -> Value {
    if reg.is_zero() {
        b.iconst(Type::I64, 0)
    } else {
        b.read_reg(reg_id(reg), Type::I64)
    }
}

/// Writes an `i64` to a guest register; writes to `x0` are dropped.
pub(crate) fn write(b: &mut BlockBuilder, reg: Reg, value: Value) {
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
                OpOp::Mul => b.binary(BinaryOp::Mul, a, c),
                OpOp::Mulh => b.binary(BinaryOp::SMulHi, a, c),
                OpOp::Mulhsu => b.binary(BinaryOp::SUMulHi, a, c),
                OpOp::Mulhu => b.binary(BinaryOp::UMulHi, a, c),
                OpOp::Div => divide(b, DivKind::Div, a, c),
                OpOp::Divu => divide(b, DivKind::Divu, a, c),
                OpOp::Rem => divide(b, DivKind::Rem, a, c),
                OpOp::Remu => divide(b, DivKind::Remu, a, c),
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
            let c = read(b, rs2);
            let v = match op {
                // Shifts use rs2 as is: the IR takes the amount modulo 32.
                Op32Op::Sllw => b.binary(BinaryOp::Shl, a, c),
                Op32Op::Srlw => b.binary(BinaryOp::UShr, a, c),
                Op32Op::Sraw => b.binary(BinaryOp::SShr, a, c),
                _ => {
                    let c = b.trunc(c, Type::I32);
                    match op {
                        Op32Op::Addw => b.binary(BinaryOp::Add, a, c),
                        Op32Op::Subw => b.binary(BinaryOp::Sub, a, c),
                        Op32Op::Mulw => b.binary(BinaryOp::Mul, a, c),
                        Op32Op::Divw => divide(b, DivKind::Div, a, c),
                        Op32Op::Divuw => divide(b, DivKind::Divu, a, c),
                        Op32Op::Remw => divide(b, DivKind::Rem, a, c),
                        _ => divide(b, DivKind::Remu, a, c),
                    }
                }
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
        Inst::Lr {
            width,
            order,
            rd,
            rs1,
        } => {
            let ty = amo_type(width);
            let addr = aligned_address(b, rs1, width);
            if order.rl {
                b.fence(FenceKind::Release);
            }
            let value = b.load(ty, addr, amo_flags(width));
            if order.aq {
                b.fence(FenceKind::Acquire);
            }
            let value = widen(b, value);
            write(b, rd, value);
            let one = b.iconst(Type::I64, 1);
            b.write_reg(RES_VALID, one);
            b.write_reg(RES_ADDR, addr);
            b.write_reg(RES_VALUE, value);
        }
        Inst::Sc {
            width,
            order,
            rd,
            rs1,
            rs2,
        } => {
            let ty = amo_type(width);
            let addr = aligned_address(b, rs1, width);
            // Reserved on this address?
            let valid = b.read_reg(RES_VALID, Type::I64);
            let zero = b.iconst(Type::I64, 0);
            let valid = b.cmp(IntCC::Ne, valid, zero);
            let res_addr = b.read_reg(RES_ADDR, Type::I64);
            let same = b.cmp(IntCC::Eq, res_addr, addr);
            let reserved = b.binary(BinaryOp::And, valid, same);
            // Store rs2 if memory still holds what lr read. Without a
            // reservation, the CAS writes back the expected value, which
            // changes nothing.
            let expected = b.read_reg(RES_VALUE, ty);
            let value = read(b, rs2);
            let value = narrow(b, value, ty);
            let new = b.select(reserved, value, expected);
            let old = b.atomic_cas(ty, addr, expected, new, amo_flags(width), mem_order(order));
            let unchanged = b.cmp(IntCC::Eq, old, expected);
            let success = b.binary(BinaryOp::And, reserved, unchanged);
            let one = b.iconst(Type::I64, 1);
            let status = b.select(success, zero, one);
            write(b, rd, status);
            b.write_reg(RES_VALID, zero);
        }
        Inst::Amo {
            op,
            width,
            order,
            rd,
            rs1,
            rs2,
        } => {
            let ty = amo_type(width);
            let addr = aligned_address(b, rs1, width);
            let value = read(b, rs2);
            let value = narrow(b, value, ty);
            let rmw = match op {
                AmoOp::Swap => AtomicRmwOp::Xchg,
                AmoOp::Add => AtomicRmwOp::Add,
                AmoOp::Xor => AtomicRmwOp::Xor,
                AmoOp::And => AtomicRmwOp::And,
                AmoOp::Or => AtomicRmwOp::Or,
                AmoOp::Min => AtomicRmwOp::SMin,
                AmoOp::Max => AtomicRmwOp::SMax,
                AmoOp::Minu => AtomicRmwOp::UMin,
                AmoOp::Maxu => AtomicRmwOp::UMax,
            };
            let old = b.atomic_rmw(rmw, ty, addr, value, amo_flags(width), mem_order(order));
            let old = widen(b, old);
            write(b, rd, old);
        }
        Inst::FLoad { .. }
        | Inst::FStore { .. }
        | Inst::FMulAdd { .. }
        | Inst::FArith { .. }
        | Inst::FSqrt { .. }
        | Inst::FSgnj { .. }
        | Inst::FMinMax { .. }
        | Inst::FCmp { .. }
        | Inst::FClass { .. }
        | Inst::FCvtToInt { .. }
        | Inst::FCvtFromInt { .. }
        | Inst::FCvtFmt { .. }
        | Inst::FMvToInt { .. }
        | Inst::FMvFromInt { .. }
        | Inst::Csr { .. } => return float::lift(b, pc, inst),
        Inst::FenceI => return Some(exit(ExitReason::SyncInstructionCache, pc, next)),
        Inst::Ecall => return Some(exit(ExitReason::Syscall, pc, next)),
        Inst::Ebreak => return Some(exit(ExitReason::Breakpoint, pc, next)),
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DivKind {
    Div,
    Divu,
    Rem,
    Remu,
}

/// RISC-V division and remainder, defined for every input: dividing by zero
/// gives all ones (quotient) or the dividend (remainder), and the signed
/// overflow `MIN / -1` gives `MIN` (quotient) or 0 (remainder). The IR leaves
/// those cases undefined, so the divisor is replaced by 1 first: `MIN / 1` is
/// already the right overflow result, and the zero case is selected after.
fn divide(b: &mut BlockBuilder, kind: DivKind, a: Value, d: Value) -> Value {
    let ty = b.value_type(a);
    let zero = b.iconst(ty, 0);
    let one = b.iconst(ty, 1);
    let by_zero = b.cmp(IntCC::Eq, d, zero);
    let unsafe_divisor = if matches!(kind, DivKind::Div | DivKind::Rem) {
        let min = b.iconst(ty, i64::MIN >> (64 - ty.bits()));
        let minus_one = b.iconst(ty, -1);
        let a_min = b.cmp(IntCC::Eq, a, min);
        let d_minus_one = b.cmp(IntCC::Eq, d, minus_one);
        let overflow = b.binary(BinaryOp::And, a_min, d_minus_one);
        b.binary(BinaryOp::Or, by_zero, overflow)
    } else {
        by_zero
    };
    let safe = b.select(unsafe_divisor, one, d);
    let (op, if_zero) = match kind {
        DivKind::Div => (BinaryOp::SDiv, b.iconst(ty, -1)),
        DivKind::Divu => (BinaryOp::UDiv, b.iconst(ty, -1)),
        DivKind::Rem => (BinaryOp::SRem, a),
        DivKind::Remu => (BinaryOp::URem, a),
    };
    let result = b.binary(op, a, safe);
    b.select(by_zero, if_zero, result)
}

const fn amo_type(width: AmoWidth) -> Type {
    match width {
        AmoWidth::W => Type::I32,
        AmoWidth::D => Type::I64,
    }
}

const fn amo_flags(width: AmoWidth) -> MemFlags {
    MemFlags {
        endian: Endian::Little,
        align: width.size(),
    }
}

const fn mem_order(order: AmoOrder) -> MemOrder {
    match (order.aq, order.rl) {
        (false, false) => MemOrder::Relaxed,
        (true, false) => MemOrder::Acquire,
        (false, true) => MemOrder::Release,
        (true, true) => MemOrder::SeqCst,
    }
}

/// The address in `rs1`, raising `misaligned_access` unless it is aligned to
/// the access width, as atomics require.
fn aligned_address(b: &mut BlockBuilder, rs1: Reg, width: AmoWidth) -> Value {
    let addr = read(b, rs1);
    let mask = b.iconst(Type::I64, i64::from(width.size()) - 1);
    let low = b.binary(BinaryOp::And, addr, mask);
    let zero = b.iconst(Type::I64, 0);
    let misaligned = b.cmp(IntCC::Ne, low, zero);
    b.trap_if(misaligned, TrapKind::MisalignedAccess);
    addr
}

/// Sign-extends a 32-bit result to 64 bits; 64-bit values pass through.
fn widen(b: &mut BlockBuilder, v: Value) -> Value {
    if b.value_type(v) == Type::I64 {
        v
    } else {
        b.sext(v, Type::I64)
    }
}

/// Truncates a 64-bit register value to `ty`.
fn narrow(b: &mut BlockBuilder, v: Value, ty: Type) -> Value {
    if ty == Type::I64 { v } else { b.trunc(v, ty) }
}

fn exit(reason: ExitReason, pc: u64, next_pc: u64) -> Terminator {
    Terminator::Exit {
        reason,
        pc,
        next_pc,
    }
}

/// `rs1 + offset`, a guest address.
pub(crate) fn address(b: &mut BlockBuilder, rs1: Reg, offset: i32) -> Value {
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
