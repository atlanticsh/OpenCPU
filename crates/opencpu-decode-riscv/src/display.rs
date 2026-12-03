//! Disassembly: [`Inst`] → assembly text.
//!
//! The format matches `llvm-mc --disassemble -M no-aliases`, with a single
//! space after the mnemonic instead of a tab: ABI register names, decimal
//! immediates, branch and jump targets as offsets from the instruction, and
//! `lui`/`auipc` immediates as the unsigned 20-bit field.

use core::fmt;

use crate::inst::{CsrSrc, FFmt, FenceSet, Inst, IntFmt, RoundingMode, csr};

impl fmt::Display for Inst {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.mnemonic();
        match *self {
            Inst::Lui { rd, imm } | Inst::Auipc { rd, imm } => {
                write!(f, "{m} {rd}, {}", (imm as u32) >> 12)
            }
            Inst::Jal { rd, offset } => write!(f, "{m} {rd}, {offset}"),
            Inst::Jalr { rd, rs1, offset } => write!(f, "{m} {rd}, {offset}({rs1})"),
            Inst::Branch {
                rs1, rs2, offset, ..
            } => write!(f, "{m} {rs1}, {rs2}, {offset}"),
            Inst::Load {
                rd, rs1, offset, ..
            } => write!(f, "{m} {rd}, {offset}({rs1})"),
            Inst::Store {
                rs1, rs2, offset, ..
            } => write!(f, "{m} {rs2}, {offset}({rs1})"),
            Inst::OpImm { rd, rs1, imm, .. } | Inst::OpImm32 { rd, rs1, imm, .. } => {
                write!(f, "{m} {rd}, {rs1}, {imm}")
            }
            Inst::Op { rd, rs1, rs2, .. } | Inst::Op32 { rd, rs1, rs2, .. } => {
                write!(f, "{m} {rd}, {rs1}, {rs2}")
            }
            Inst::Fence { pred, succ } => write!(f, "{m} {pred}, {succ}"),
            Inst::FenceTso | Inst::FenceI | Inst::Ecall | Inst::Ebreak => f.write_str(m),
            Inst::FLoad {
                rd, rs1, offset, ..
            } => write!(f, "{m} {rd}, {offset}({rs1})"),
            Inst::FStore {
                rs1, rs2, offset, ..
            } => write!(f, "{m} {rs2}, {offset}({rs1})"),
            Inst::FMulAdd {
                rm,
                rd,
                rs1,
                rs2,
                rs3,
                ..
            } => write!(f, "{m} {rd}, {rs1}, {rs2}, {rs3}, {}", rm.mnemonic()),
            Inst::FArith {
                rm, rd, rs1, rs2, ..
            } => write!(f, "{m} {rd}, {rs1}, {rs2}, {}", rm.mnemonic()),
            Inst::FSqrt { rm, rd, rs1, .. } => write!(f, "{m} {rd}, {rs1}, {}", rm.mnemonic()),
            Inst::FSgnj { rd, rs1, rs2, .. } | Inst::FMinMax { rd, rs1, rs2, .. } => {
                write!(f, "{m} {rd}, {rs1}, {rs2}")
            }
            Inst::FCmp { rd, rs1, rs2, .. } => write!(f, "{m} {rd}, {rs1}, {rs2}"),
            Inst::FClass { rd, rs1, .. } | Inst::FMvToInt { rd, rs1, .. } => {
                write!(f, "{m} {rd}, {rs1}")
            }
            Inst::FMvFromInt { rd, rs1, .. } => write!(f, "{m} {rd}, {rs1}"),
            Inst::FCvtToInt { rm, rd, rs1, .. } => {
                write!(f, "{m} {rd}, {rs1}, {}", rm.mnemonic())
            }
            Inst::FCvtFromInt {
                fmt,
                int,
                rm,
                rd,
                rs1,
            } => {
                // Exact conversions omit the default rounding mode.
                let exact = fmt == FFmt::D && matches!(int, IntFmt::W | IntFmt::Wu);
                write!(f, "{m} {rd}, {rs1}")?;
                rounding(f, rm, exact)
            }
            Inst::FCvtFmt { to, rm, rd, rs1 } => {
                write!(f, "{m} {rd}, {rs1}")?;
                rounding(f, rm, to == FFmt::D)
            }
            Inst::Csr { rd, csr, src, .. } => {
                write!(f, "{m} {rd}, ")?;
                match csr::name(csr) {
                    Some(name) => f.write_str(name)?,
                    None => write!(f, "{csr}")?,
                }
                match src {
                    CsrSrc::Reg(rs1) => write!(f, ", {rs1}"),
                    CsrSrc::Imm(imm) => write!(f, ", {imm}"),
                }
            }
            Inst::Lr { order, rd, rs1, .. } => write!(f, "{m}{} {rd}, ({rs1})", order.suffix()),
            Inst::Sc {
                order,
                rd,
                rs1,
                rs2,
                ..
            }
            | Inst::Amo {
                order,
                rd,
                rs1,
                rs2,
                ..
            } => write!(f, "{m}{} {rd}, {rs2}, ({rs1})", order.suffix()),
        }
    }
}

impl fmt::Display for FenceSet {
    /// `iorw` letters for the bits that are set, or `0` for the empty set.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("0");
        }
        for (set, letter) in [
            (FenceSet::I, "i"),
            (FenceSet::O, "o"),
            (FenceSet::R, "r"),
            (FenceSet::W, "w"),
        ] {
            if self.contains(set) {
                f.write_str(letter)?;
            }
        }
        Ok(())
    }
}

/// `, rm` after an instruction's operands; omitted for the default mode
/// when `omit_rne` (exact conversions).
fn rounding(f: &mut fmt::Formatter<'_>, rm: RoundingMode, omit_rne: bool) -> fmt::Result {
    if omit_rne && rm == RoundingMode::Rne {
        Ok(())
    } else {
        write!(f, ", {}", rm.mnemonic())
    }
}
