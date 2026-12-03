//! The C extension: 16-bit instructions expanded to their 32-bit equivalents.
//!
//! Every compressed instruction is a short form of a base instruction, so
//! decoding produces the same [`Inst`] the base encoding would (`c.addi a0, 1`
//! is `addi a0, a0, 1`), and the lifter needs no knowledge of the C extension
//! beyond the 2-byte length.
//!
//! Supported: all of RV64C, including the double-precision loads and
//! stores (`c.fld`, `c.fsd`, `c.fldsp`, `c.fsdsp`). HINT encodings decode as
//! the no-op they expand to.

use crate::decode::DecodeError;
use crate::inst::{BranchOp, FFmt, Inst, LoadOp, Op32Op, OpImm32Op, OpImmOp, OpOp, StoreOp};
use crate::{FReg, Reg};

/// Sign-extends the low `bits` bits of `x`.
const fn sext(x: u32, bits: u32) -> i32 {
    ((x << (32 - bits)) as i32) >> (32 - bits)
}

/// A register in bits 4:2 or 9:7 of the 3-bit forms (`x8`…`x15`).
const fn creg(field: u32) -> Reg {
    Reg::from_field(8 + (field & 0b111))
}

/// Decodes a 16-bit compressed instruction into its 32-bit equivalent.
///
/// `half` must be a compressed parcel (low two bits not `11`); others are
/// rejected as illegal.
pub fn decode_compressed(half: u16) -> Result<Inst, DecodeError> {
    let h = u32::from(half);
    let illegal = Err(DecodeError::Illegal { word: h });

    let funct3 = h >> 13;
    let rd = Reg::from_field(h >> 7); // also rs1 in the CR/CI forms
    let rs2 = Reg::from_field(h >> 2);
    let rd_c = creg(h >> 2); // rd' / rs2' in bits 4:2
    let rs1_c = creg(h >> 7); // rs1' / rd' in bits 9:7
    // CI-format 6-bit immediate: bit 12 and bits 6:2.
    let imm6 = ((h >> 7) & 0x20) | ((h >> 2) & 0x1f);

    let inst = match (h & 0b11, funct3) {
        // Quadrant 0.
        (0b00, 0b000) => {
            // c.addi4spn rd', sp, nzuimm
            let imm = ((h >> 7) & 0x30) | ((h >> 1) & 0x3c0) | ((h >> 4) & 0x4) | ((h >> 2) & 0x8);
            if imm == 0 {
                return illegal;
            }
            addi(rd_c, Reg::SP, imm as i32)
        }
        (0b00, 0b001) => Inst::FLoad {
            fmt: FFmt::D,
            rd: FReg::from_field(8 + ((h >> 2) & 0b111)),
            rs1: rs1_c,
            offset: ld_offset(h),
        },
        (0b00, 0b101) => Inst::FStore {
            fmt: FFmt::D,
            rs1: rs1_c,
            rs2: FReg::from_field(8 + ((h >> 2) & 0b111)),
            offset: ld_offset(h),
        },
        (0b00, 0b010) => Inst::Load {
            op: LoadOp::Lw,
            rd: rd_c,
            rs1: rs1_c,
            offset: lw_offset(h),
        },
        (0b00, 0b011) => Inst::Load {
            op: LoadOp::Ld,
            rd: rd_c,
            rs1: rs1_c,
            offset: ld_offset(h),
        },
        (0b00, 0b110) => Inst::Store {
            op: StoreOp::Sw,
            rs1: rs1_c,
            rs2: rd_c,
            offset: lw_offset(h),
        },
        (0b00, 0b111) => Inst::Store {
            op: StoreOp::Sd,
            rs1: rs1_c,
            rs2: rd_c,
            offset: ld_offset(h),
        },

        // Quadrant 1.
        (0b01, 0b000) => addi(rd, rd, sext(imm6, 6)), // c.addi, c.nop
        (0b01, 0b001) => {
            if rd.is_zero() {
                return illegal;
            }
            Inst::OpImm32 {
                op: OpImm32Op::Addiw,
                rd,
                rs1: rd,
                imm: sext(imm6, 6),
            }
        }
        (0b01, 0b010) => addi(rd, Reg::ZERO, sext(imm6, 6)), // c.li
        (0b01, 0b011) if rd == Reg::SP => {
            // c.addi16sp sp, nzimm
            let imm = ((h >> 3) & 0x200)
                | ((h >> 2) & 0x10)
                | ((h << 1) & 0x40)
                | ((h << 4) & 0x180)
                | ((h << 3) & 0x20);
            if imm == 0 {
                return illegal;
            }
            addi(Reg::SP, Reg::SP, sext(imm, 10))
        }
        (0b01, 0b011) => {
            // c.lui rd, nzimm
            if imm6 == 0 {
                return illegal;
            }
            Inst::Lui {
                rd,
                imm: sext(imm6, 6) << 12,
            }
        }
        (0b01, 0b100) => {
            let shamt = imm6 as i32;
            match (h >> 10) & 0b11 {
                0b00 => op_imm(OpImmOp::Srli, rs1_c, shamt),
                0b01 => op_imm(OpImmOp::Srai, rs1_c, shamt),
                0b10 => op_imm(OpImmOp::Andi, rs1_c, sext(imm6, 6)),
                _ => {
                    let (rd, rs1, rs2) = (rs1_c, rs1_c, rd_c);
                    match ((h >> 12) & 1, (h >> 5) & 0b11) {
                        (0, 0b00) => op(OpOp::Sub, rd, rs1, rs2),
                        (0, 0b01) => op(OpOp::Xor, rd, rs1, rs2),
                        (0, 0b10) => op(OpOp::Or, rd, rs1, rs2),
                        (0, _) => op(OpOp::And, rd, rs1, rs2),
                        (_, 0b00) => op32(Op32Op::Subw, rd, rs1, rs2),
                        (_, 0b01) => op32(Op32Op::Addw, rd, rs1, rs2),
                        _ => return illegal,
                    }
                }
            }
        }
        (0b01, 0b101) => {
            // c.j offset
            let imm = ((h >> 1) & 0x800)
                | ((h >> 7) & 0x10)
                | ((h >> 1) & 0x300)
                | ((h << 2) & 0x400)
                | ((h >> 1) & 0x40)
                | ((h << 1) & 0x80)
                | ((h >> 2) & 0xe)
                | ((h << 3) & 0x20);
            Inst::Jal {
                rd: Reg::ZERO,
                offset: sext(imm, 12),
            }
        }
        (0b01, 0b110 | 0b111) => {
            // c.beqz / c.bnez rs1', offset
            let imm = ((h >> 4) & 0x100)
                | ((h >> 7) & 0x18)
                | ((h << 1) & 0xc0)
                | ((h >> 2) & 0x6)
                | ((h << 3) & 0x20);
            Inst::Branch {
                op: if funct3 == 0b110 {
                    BranchOp::Beq
                } else {
                    BranchOp::Bne
                },
                rs1: rs1_c,
                rs2: Reg::ZERO,
                offset: sext(imm, 9),
            }
        }

        // Quadrant 2.
        (0b10, 0b000) => Inst::OpImm {
            op: OpImmOp::Slli,
            rd,
            rs1: rd,
            imm: imm6 as i32,
        },
        (0b10, 0b001) => Inst::FLoad {
            // c.fldsp rd, offset(sp): any register, f0 included
            fmt: FFmt::D,
            rd: FReg::from_field(h >> 7),
            rs1: Reg::SP,
            offset: (((h >> 7) & 0x20) | ((h >> 2) & 0x18) | ((h << 4) & 0x1c0)) as i32,
        },
        (0b10, 0b101) => Inst::FStore {
            // c.fsdsp rs2, offset(sp)
            fmt: FFmt::D,
            rs1: Reg::SP,
            rs2: FReg::from_field(h >> 2),
            offset: (((h >> 7) & 0x38) | ((h >> 1) & 0x1c0)) as i32,
        },
        (0b10, 0b010) => {
            // c.lwsp rd, offset(sp)
            if rd.is_zero() {
                return illegal;
            }
            let imm = ((h >> 7) & 0x20) | ((h >> 2) & 0x1c) | ((h << 4) & 0xc0);
            Inst::Load {
                op: LoadOp::Lw,
                rd,
                rs1: Reg::SP,
                offset: imm as i32,
            }
        }
        (0b10, 0b011) => {
            // c.ldsp rd, offset(sp)
            if rd.is_zero() {
                return illegal;
            }
            let imm = ((h >> 7) & 0x20) | ((h >> 2) & 0x18) | ((h << 4) & 0x1c0);
            Inst::Load {
                op: LoadOp::Ld,
                rd,
                rs1: Reg::SP,
                offset: imm as i32,
            }
        }
        (0b10, 0b100) => match ((h >> 12) & 1, rd.is_zero(), rs2.is_zero()) {
            (0, true, true) => return illegal, // c.jr with rs1 = x0 is reserved
            (0, false, true) => Inst::Jalr {
                rd: Reg::ZERO,
                rs1: rd,
                offset: 0,
            },
            (0, _, false) => op(OpOp::Add, rd, Reg::ZERO, rs2), // c.mv
            (_, true, true) => Inst::Ebreak,
            (_, false, true) => Inst::Jalr {
                rd: Reg::RA,
                rs1: rd,
                offset: 0,
            },
            (_, _, false) => op(OpOp::Add, rd, rd, rs2), // c.add
        },
        (0b10, 0b110) => Inst::Store {
            op: StoreOp::Sw,
            rs1: Reg::SP,
            rs2,
            offset: (((h >> 7) & 0x3c) | ((h >> 1) & 0xc0)) as i32,
        },
        (0b10, 0b111) => Inst::Store {
            op: StoreOp::Sd,
            rs1: Reg::SP,
            rs2,
            offset: (((h >> 7) & 0x38) | ((h >> 1) & 0x1c0)) as i32,
        },

        // Quadrant 0 funct3 100 (reserved) and 32-bit parcels.
        _ => return illegal,
    };
    Ok(inst)
}

/// `c.lw`/`c.sw` offset: bits 12:10 → 5:3, bit 6 → 2, bit 5 → 6.
const fn lw_offset(h: u32) -> i32 {
    (((h >> 7) & 0x38) | ((h >> 4) & 0x4) | ((h << 1) & 0x40)) as i32
}

/// `c.ld`/`c.sd` offset: bits 12:10 → 5:3, bits 6:5 → 7:6.
const fn ld_offset(h: u32) -> i32 {
    (((h >> 7) & 0x38) | ((h << 1) & 0xc0)) as i32
}

const fn addi(rd: Reg, rs1: Reg, imm: i32) -> Inst {
    Inst::OpImm {
        op: OpImmOp::Addi,
        rd,
        rs1,
        imm,
    }
}

/// An OP-IMM instruction whose destination is also its source.
const fn op_imm(op: OpImmOp, rd: Reg, imm: i32) -> Inst {
    Inst::OpImm {
        op,
        rd,
        rs1: rd,
        imm,
    }
}

const fn op(op: OpOp, rd: Reg, rs1: Reg, rs2: Reg) -> Inst {
    Inst::Op { op, rd, rs1, rs2 }
}

const fn op32(op: Op32Op, rd: Reg, rs1: Reg, rs2: Reg) -> Inst {
    Inst::Op32 { op, rd, rs1, rs2 }
}
