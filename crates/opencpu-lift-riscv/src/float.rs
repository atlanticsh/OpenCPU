//! The F and D extensions and Zicsr.
//!
//! - Floating-point registers are 64 bits. A single-precision value is
//!   NaN-boxed: stored with the upper 32 bits all ones. Reading a
//!   single-precision operand that is not properly boxed gives the
//!   canonical NaN, as the specification requires.
//! - Rounded operations become IR `Float` operations. The rounding mode is
//!   the instruction's, or `frm` for `dyn`; an invalid `frm` raises an
//!   illegal-instruction exception. The exception flags every operation
//!   raises are or-ed into `fflags`.
//! - Sign injection and moves are plain bit operations.
//! - CSRs: `fflags`, `frm` and `fcsr` (views of [`FCSR`]), and the read-only
//!   counters `cycle`, `instret` ([`CYCLE`]) and `time` ([`TIME`]). Other
//!   CSRs, and writes to the read-only ones, raise illegal instruction.

use opencpu_decode_riscv::{
    CsrOp, CsrSrc, FArithOp, FCmpOp, FFmt, FMinMaxOp, FReg, FSgnjOp, FmaOp, Inst, IntFmt, Reg,
    RoundingMode, csr,
};
use opencpu_ir::{
    BinaryOp, BlockBuilder, FloatFormat, FloatOp, IntCC, MemFlags, Terminator, TrapKind, Type,
    UnaryOp, Value,
};

use crate::{CYCLE, FCSR, TIME, address, freg_id, read, write};

const CANONICAL_NAN_32: i64 = 0x7fc0_0000;

fn format(fmt: FFmt) -> FloatFormat {
    match fmt {
        FFmt::S => FloatFormat::F32,
        FFmt::D => FloatFormat::F64,
    }
}

/// Reads a floating-point register as `fmt` (`i32` or `i64` bits),
/// unboxing single-precision values.
fn read_f(b: &mut BlockBuilder, reg: FReg, fmt: FFmt) -> Value {
    let raw = b.read_reg(freg_id(reg), Type::I64);
    if fmt == FFmt::D {
        return raw;
    }
    let shift = b.iconst(Type::I64, 32);
    let high = b.binary(BinaryOp::UShr, raw, shift);
    let ones = b.iconst(Type::I64, 0xffff_ffff);
    let boxed = b.cmp(IntCC::Eq, high, ones);
    let low = b.trunc(raw, Type::I32);
    let nan = b.iconst(Type::I32, CANONICAL_NAN_32);
    b.select(boxed, low, nan)
}

/// Writes `fmt` bits to a floating-point register, NaN-boxing singles.
fn write_f(b: &mut BlockBuilder, reg: FReg, fmt: FFmt, value: Value) {
    let full = if fmt == FFmt::D {
        value
    } else {
        let wide = b.zext(value, Type::I64);
        let boxing = b.iconst(Type::I64, !0xffff_ffff);
        b.binary(BinaryOp::Or, wide, boxing)
    };
    b.write_reg(freg_id(reg), full);
}

/// The `fcsr` byte.
fn read_fcsr(b: &mut BlockBuilder) -> Value {
    b.read_reg(FCSR, Type::I8)
}

/// The rounding mode as an `i8`: the instruction's, or `frm` for `dyn`,
/// which must hold a valid mode (0-4).
fn rounding_mode(b: &mut BlockBuilder, rm: RoundingMode) -> Value {
    if rm != RoundingMode::Dyn {
        return b.iconst(Type::I8, rm.bits().into());
    }
    let fcsr = read_fcsr(b);
    let five = b.iconst(Type::I8, 5);
    let frm = b.binary(BinaryOp::UShr, fcsr, five);
    let four = b.iconst(Type::I8, 4);
    let invalid = b.cmp(IntCC::UGt, frm, four);
    b.trap_if(invalid, TrapKind::IllegalInstruction);
    frm
}

/// Runs a float operation, accumulates its flags into `fflags` and returns
/// the result's low 64 bits.
fn float(b: &mut BlockBuilder, op: FloatOp, fmt: FFmt, args: [Value; 3], rm: Value) -> Value {
    let result = b.float(op, format(fmt), args, rm);
    let shift = b.iconst(Type::I128, 64);
    let flags = b.binary(BinaryOp::UShr, result, shift);
    let flags = b.trunc(flags, Type::I8);
    let fcsr = read_fcsr(b);
    let fcsr = b.binary(BinaryOp::Or, fcsr, flags);
    b.write_reg(FCSR, fcsr);
    b.trunc(result, Type::I64)
}

/// Narrows a 64-bit float result to `fmt`'s carrier.
fn narrow(b: &mut BlockBuilder, v: Value, fmt: FFmt) -> Value {
    if fmt == FFmt::D {
        v
    } else {
        b.trunc(v, Type::I32)
    }
}

/// Lifts one floating-point or CSR instruction.
pub(crate) fn lift(b: &mut BlockBuilder, pc: u64, inst: Inst) -> Option<Terminator> {
    match inst {
        Inst::FLoad {
            fmt,
            rd,
            rs1,
            offset,
        } => {
            let addr = address(b, rs1, offset);
            let ty = format(fmt).carrier();
            let v = b.load(ty, addr, MemFlags::LITTLE);
            write_f(b, rd, fmt, v);
        }
        Inst::FStore {
            fmt,
            rs1,
            rs2,
            offset,
        } => {
            // Stores move the low bits as they are, boxed or not.
            let addr = address(b, rs1, offset);
            let v = b.read_reg(freg_id(rs2), format(fmt).carrier());
            b.store(addr, v, MemFlags::LITTLE);
        }
        Inst::FMulAdd {
            op,
            fmt,
            rm,
            rd,
            rs1,
            rs2,
            rs3,
        } => {
            let args = [
                read_f(b, rs1, fmt),
                read_f(b, rs2, fmt),
                read_f(b, rs3, fmt),
            ];
            let rm = rounding_mode(b, rm);
            let op = match op {
                FmaOp::Madd => FloatOp::MulAdd,
                FmaOp::Msub => FloatOp::MulSub,
                FmaOp::Nmsub => FloatOp::NegMulSub,
                FmaOp::Nmadd => FloatOp::NegMulAdd,
            };
            let r = float(b, op, fmt, args, rm);
            let r = narrow(b, r, fmt);
            write_f(b, rd, fmt, r);
        }
        Inst::FArith {
            op,
            fmt,
            rm,
            rd,
            rs1,
            rs2,
        } => {
            let x = read_f(b, rs1, fmt);
            let y = read_f(b, rs2, fmt);
            let rm = rounding_mode(b, rm);
            let op = match op {
                FArithOp::Add => FloatOp::Add,
                FArithOp::Sub => FloatOp::Sub,
                FArithOp::Mul => FloatOp::Mul,
                FArithOp::Div => FloatOp::Div,
            };
            let r = float(b, op, fmt, [x, y, x], rm);
            let r = narrow(b, r, fmt);
            write_f(b, rd, fmt, r);
        }
        Inst::FSqrt { fmt, rm, rd, rs1 } => {
            let x = read_f(b, rs1, fmt);
            let rm = rounding_mode(b, rm);
            let r = float(b, FloatOp::Sqrt, fmt, [x, x, x], rm);
            let r = narrow(b, r, fmt);
            write_f(b, rd, fmt, r);
        }
        Inst::FSgnj {
            op,
            fmt,
            rd,
            rs1,
            rs2,
        } => {
            let ty = format(fmt).carrier();
            let x = read_f(b, rs1, fmt);
            let y = read_f(b, rs2, fmt);
            let sign = b.iconst(ty, i64::MIN >> (64 - ty.bits()));
            let magnitude = b.unary(UnaryOp::Not, sign);
            let r = match op {
                FSgnjOp::J | FSgnjOp::JN => {
                    let body = b.binary(BinaryOp::And, x, magnitude);
                    let y = if op == FSgnjOp::JN {
                        b.unary(UnaryOp::Not, y)
                    } else {
                        y
                    };
                    let s = b.binary(BinaryOp::And, y, sign);
                    b.binary(BinaryOp::Or, body, s)
                }
                FSgnjOp::JX => {
                    let s = b.binary(BinaryOp::And, y, sign);
                    b.binary(BinaryOp::Xor, x, s)
                }
            };
            write_f(b, rd, fmt, r);
        }
        Inst::FMinMax {
            op,
            fmt,
            rd,
            rs1,
            rs2,
        } => {
            let x = read_f(b, rs1, fmt);
            let y = read_f(b, rs2, fmt);
            let rm = b.iconst(Type::I8, 0);
            let op = match op {
                FMinMaxOp::Min => FloatOp::Min,
                FMinMaxOp::Max => FloatOp::Max,
            };
            let r = float(b, op, fmt, [x, y, x], rm);
            let r = narrow(b, r, fmt);
            write_f(b, rd, fmt, r);
        }
        Inst::FCmp {
            op,
            fmt,
            rd,
            rs1,
            rs2,
        } => {
            let x = read_f(b, rs1, fmt);
            let y = read_f(b, rs2, fmt);
            let rm = b.iconst(Type::I8, 0);
            let op = match op {
                FCmpOp::Eq => FloatOp::Eq,
                FCmpOp::Lt => FloatOp::Lt,
                FCmpOp::Le => FloatOp::Le,
            };
            let r = float(b, op, fmt, [x, y, x], rm);
            write(b, rd, r);
        }
        Inst::FClass { fmt, rd, rs1 } => {
            let x = read_f(b, rs1, fmt);
            let rm = b.iconst(Type::I8, 0);
            let r = float(b, FloatOp::Class, fmt, [x, x, x], rm);
            write(b, rd, r);
        }
        Inst::FCvtToInt {
            fmt,
            int,
            rm,
            rd,
            rs1,
        } => {
            let x = read_f(b, rs1, fmt);
            let rm = rounding_mode(b, rm);
            let op = match int {
                IntFmt::W => FloatOp::ToI32,
                IntFmt::Wu => FloatOp::ToU32,
                IntFmt::L => FloatOp::ToI64,
                IntFmt::Lu => FloatOp::ToU64,
            };
            let r = float(b, op, fmt, [x, x, x], rm);
            write(b, rd, r);
        }
        Inst::FCvtFromInt {
            fmt,
            int,
            rm,
            rd,
            rs1,
        } => {
            let v = read(b, rs1);
            let (op, v) = match int {
                IntFmt::W => (FloatOp::FromI32, b.trunc(v, Type::I32)),
                IntFmt::Wu => (FloatOp::FromU32, b.trunc(v, Type::I32)),
                IntFmt::L => (FloatOp::FromI64, v),
                IntFmt::Lu => (FloatOp::FromU64, v),
            };
            let rm = rounding_mode(b, rm);
            let r = float(b, op, fmt, [v, v, v], rm);
            let r = narrow(b, r, fmt);
            write_f(b, rd, fmt, r);
        }
        Inst::FCvtFmt { to, rm, rd, rs1 } => {
            let (from, op) = match to {
                FFmt::S => (FFmt::D, FloatOp::ToF32),
                FFmt::D => (FFmt::S, FloatOp::ToF64),
            };
            let x = read_f(b, rs1, from);
            let rm = rounding_mode(b, rm);
            let r = float(b, op, from, [x, x, x], rm);
            let r = narrow(b, r, to);
            write_f(b, rd, to, r);
        }
        Inst::FMvToInt { fmt, rd, rs1 } => {
            // Moves the bits as they are; singles are sign-extended.
            let v = b.read_reg(freg_id(rs1), format(fmt).carrier());
            let v = if fmt == FFmt::S {
                b.sext(v, Type::I64)
            } else {
                v
            };
            write(b, rd, v);
        }
        Inst::FMvFromInt { fmt, rd, rs1 } => {
            let v = read(b, rs1);
            let v = narrow(b, v, fmt);
            write_f(b, rd, fmt, v);
        }
        Inst::Csr { op, rd, csr, src } => return lift_csr(b, pc, op, rd, csr, src),
        _ => unreachable!("not a floating-point or CSR instruction"),
    }
    None
}

fn lift_csr(
    b: &mut BlockBuilder,
    pc: u64,
    op: CsrOp,
    rd: Reg,
    number: u16,
    src: CsrSrc,
) -> Option<Terminator> {
    // Set and clear with x0 (or immediate 0) only read.
    let writes = match (op, src) {
        (CsrOp::Rw, _) => true,
        (_, CsrSrc::Reg(r)) => !r.is_zero(),
        (_, CsrSrc::Imm(imm)) => imm != 0,
    };
    let read_only = matches!(number, csr::CYCLE | csr::TIME | csr::INSTRET);
    let known = read_only || matches!(number, csr::FFLAGS | csr::FRM | csr::FCSR);
    if !known || (read_only && writes) {
        return Some(Terminator::Trap {
            kind: TrapKind::IllegalInstruction,
            pc,
        });
    }

    // The operand is read before rd is written: rd may be rs1.
    let operand = match src {
        CsrSrc::Reg(r) => read(b, r),
        CsrSrc::Imm(imm) => b.iconst(Type::I64, imm.into()),
    };
    let old = match number {
        csr::CYCLE | csr::INSTRET => b.read_reg(CYCLE, Type::I64),
        csr::TIME => b.read_reg(TIME, Type::I64),
        _ => {
            let fcsr = read_fcsr(b);
            let (shift, mask) = field(number);
            let shift = b.iconst(Type::I8, shift);
            let mask = b.iconst(Type::I8, mask);
            let v = b.binary(BinaryOp::UShr, fcsr, shift);
            let v = b.binary(BinaryOp::And, v, mask);
            b.zext(v, Type::I64)
        }
    };
    if writes {
        let new = match op {
            CsrOp::Rw => operand,
            CsrOp::Rs => b.binary(BinaryOp::Or, old, operand),
            CsrOp::Rc => {
                let keep = b.unary(UnaryOp::Not, operand);
                b.binary(BinaryOp::And, old, keep)
            }
        };
        // Replace the CSR's field of fcsr.
        let (shift, mask) = field(number);
        let new = b.trunc(new, Type::I8);
        let mask_v = b.iconst(Type::I8, mask);
        let new = b.binary(BinaryOp::And, new, mask_v);
        let shift_v = b.iconst(Type::I8, shift);
        let new = b.binary(BinaryOp::Shl, new, shift_v);
        let fcsr = read_fcsr(b);
        let hole = b.iconst(Type::I8, !(mask << shift));
        let kept = b.binary(BinaryOp::And, fcsr, hole);
        let fcsr = b.binary(BinaryOp::Or, kept, new);
        b.write_reg(FCSR, fcsr);
    }
    write(b, rd, old);
    None
}

/// Bit position and width mask of a floating-point CSR within `fcsr`.
fn field(number: u16) -> (i64, i64) {
    match number {
        csr::FFLAGS => (0, 0x1f),
        csr::FRM => (5, 0x7),
        _ => (0, 0xff), // fcsr
    }
}
