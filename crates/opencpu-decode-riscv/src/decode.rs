//! Binary encoding → [`Inst`].

use core::fmt;

use crate::Reg;
use crate::compressed::decode_compressed;
use crate::inst::{
    AmoOp, AmoOrder, AmoWidth, BranchOp, FenceSet, Inst, LoadOp, Op32Op, OpImm32Op, OpImmOp, OpOp,
    StoreOp,
};

/// Why a byte sequence could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecodeError {
    /// Fewer bytes are available than the instruction's length requires.
    /// Happens at the end of a buffer or of a mapped page.
    Truncated { needed: usize, available: usize },
    /// A 16-bit compressed parcel given to [`decode_word`], which only takes
    /// 32-bit instructions. Use [`decode`] or
    /// [`decode_compressed`](crate::decode_compressed) for it.
    Compressed { half: u16 },
    /// A 48-bit or longer instruction encoding, which no ratified extension uses.
    UnsupportedLength { half: u16 },
    /// Not a valid instruction in the supported ISA (RV64IMAC + Zifencei). For
    /// a 16-bit instruction, `word` holds the parcel; the all-zero parcel is
    /// illegal in every RISC-V configuration.
    Illegal { word: u32 },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            DecodeError::Truncated { needed, available } => {
                write!(
                    f,
                    "truncated instruction: needs {needed} bytes, {available} available"
                )
            }
            DecodeError::Compressed { half } => {
                write!(f, "{half:#06x} is a 16-bit instruction, not a 32-bit word")
            }
            DecodeError::UnsupportedLength { half } => {
                write!(
                    f,
                    "instruction starting with {half:#06x} is longer than 32 bits"
                )
            }
            DecodeError::Illegal { word } => write!(f, "illegal instruction {word:#010x}"),
        }
    }
}

impl core::error::Error for DecodeError {}

/// The length in bytes of the instruction whose first 16-bit parcel is `half`:
/// 2 for compressed instructions, 4 for standard ones, `None` for 48-bit and
/// longer encodings.
pub const fn instruction_len(half: u16) -> Option<usize> {
    if half & 0b11 != 0b11 {
        Some(2)
    } else if half & 0b1_1100 != 0b1_1100 {
        Some(4)
    } else {
        None
    }
}

/// Decodes the instruction at the start of `bytes` (little-endian).
///
/// Returns the instruction and its length in bytes. Only as many bytes as the
/// instruction needs are read, so `bytes` may extend past it.
pub fn decode(bytes: &[u8]) -> Result<(Inst, usize), DecodeError> {
    let [b0, b1, rest @ ..] = bytes else {
        return Err(DecodeError::Truncated {
            needed: 2,
            available: bytes.len(),
        });
    };
    let half = u16::from_le_bytes([*b0, *b1]);
    match instruction_len(half) {
        Some(2) => decode_compressed(half).map(|inst| (inst, 2)),
        Some(_) => {
            let [b2, b3, ..] = rest else {
                return Err(DecodeError::Truncated {
                    needed: 4,
                    available: bytes.len(),
                });
            };
            let word = u32::from_le_bytes([*b0, *b1, *b2, *b3]);
            decode_word(word).map(|inst| (inst, 4))
        }
        None => Err(DecodeError::UnsupportedLength { half }),
    }
}

// Major opcodes (bits 6:0).
const LOAD: u32 = 0b000_0011;
const MISC_MEM: u32 = 0b000_1111;
const OP_IMM: u32 = 0b001_0011;
const AUIPC: u32 = 0b001_0111;
const OP_IMM_32: u32 = 0b001_1011;
const STORE: u32 = 0b010_0011;
const OP: u32 = 0b011_0011;
const LUI: u32 = 0b011_0111;
const OP_32: u32 = 0b011_1011;
const BRANCH: u32 = 0b110_0011;
const JALR: u32 = 0b110_0111;
const JAL: u32 = 0b110_1111;
const SYSTEM: u32 = 0b111_0011;
const AMO: u32 = 0b010_1111;

const ECALL: u32 = 0x0000_0073;
const EBREAK: u32 = 0x0010_0073;

/// Decodes a 32-bit instruction word.
///
/// Words whose low two bits are not `11` are compressed parcels and are
/// rejected with [`DecodeError::Compressed`]; use [`decode`] for byte streams.
pub fn decode_word(word: u32) -> Result<Inst, DecodeError> {
    let half = word as u16;
    match instruction_len(half) {
        Some(2) => return Err(compressed(half)),
        Some(_) => {}
        None => return Err(DecodeError::UnsupportedLength { half }),
    }

    let illegal = Err(DecodeError::Illegal { word });
    let rd = Reg::from_field(word >> 7);
    let rs1 = Reg::from_field(word >> 15);
    let rs2 = Reg::from_field(word >> 20);
    let funct3 = (word >> 12) & 0b111;
    let funct7 = word >> 25;

    let inst = match word & 0x7f {
        LUI => Inst::Lui {
            rd,
            imm: u_imm(word),
        },
        AUIPC => Inst::Auipc {
            rd,
            imm: u_imm(word),
        },
        JAL => Inst::Jal {
            rd,
            offset: j_imm(word),
        },
        JALR => match funct3 {
            0b000 => Inst::Jalr {
                rd,
                rs1,
                offset: i_imm(word),
            },
            _ => return illegal,
        },
        BRANCH => {
            let op = match funct3 {
                0b000 => BranchOp::Beq,
                0b001 => BranchOp::Bne,
                0b100 => BranchOp::Blt,
                0b101 => BranchOp::Bge,
                0b110 => BranchOp::Bltu,
                0b111 => BranchOp::Bgeu,
                _ => return illegal,
            };
            Inst::Branch {
                op,
                rs1,
                rs2,
                offset: b_imm(word),
            }
        }
        LOAD => {
            let op = match funct3 {
                0b000 => LoadOp::Lb,
                0b001 => LoadOp::Lh,
                0b010 => LoadOp::Lw,
                0b011 => LoadOp::Ld,
                0b100 => LoadOp::Lbu,
                0b101 => LoadOp::Lhu,
                0b110 => LoadOp::Lwu,
                _ => return illegal,
            };
            Inst::Load {
                op,
                rd,
                rs1,
                offset: i_imm(word),
            }
        }
        STORE => {
            let op = match funct3 {
                0b000 => StoreOp::Sb,
                0b001 => StoreOp::Sh,
                0b010 => StoreOp::Sw,
                0b011 => StoreOp::Sd,
                _ => return illegal,
            };
            Inst::Store {
                op,
                rs1,
                rs2,
                offset: s_imm(word),
            }
        }
        OP_IMM => {
            // RV64 shifts take a 6-bit shift amount; bits 31:26 select the shift.
            let shamt = ((word >> 20) & 0x3f) as i32;
            let shift_kind = word >> 26;
            let (op, imm) = match funct3 {
                0b000 => (OpImmOp::Addi, i_imm(word)),
                0b010 => (OpImmOp::Slti, i_imm(word)),
                0b011 => (OpImmOp::Sltiu, i_imm(word)),
                0b100 => (OpImmOp::Xori, i_imm(word)),
                0b110 => (OpImmOp::Ori, i_imm(word)),
                0b111 => (OpImmOp::Andi, i_imm(word)),
                0b001 if shift_kind == 0b00_0000 => (OpImmOp::Slli, shamt),
                0b101 if shift_kind == 0b00_0000 => (OpImmOp::Srli, shamt),
                0b101 if shift_kind == 0b01_0000 => (OpImmOp::Srai, shamt),
                _ => return illegal,
            };
            Inst::OpImm { op, rd, rs1, imm }
        }
        OP => {
            let op = match (funct7, funct3) {
                (0b000_0000, 0b000) => OpOp::Add,
                (0b010_0000, 0b000) => OpOp::Sub,
                (0b000_0000, 0b001) => OpOp::Sll,
                (0b000_0000, 0b010) => OpOp::Slt,
                (0b000_0000, 0b011) => OpOp::Sltu,
                (0b000_0000, 0b100) => OpOp::Xor,
                (0b000_0000, 0b101) => OpOp::Srl,
                (0b010_0000, 0b101) => OpOp::Sra,
                (0b000_0000, 0b110) => OpOp::Or,
                (0b000_0000, 0b111) => OpOp::And,
                (0b000_0001, 0b000) => OpOp::Mul,
                (0b000_0001, 0b001) => OpOp::Mulh,
                (0b000_0001, 0b010) => OpOp::Mulhsu,
                (0b000_0001, 0b011) => OpOp::Mulhu,
                (0b000_0001, 0b100) => OpOp::Div,
                (0b000_0001, 0b101) => OpOp::Divu,
                (0b000_0001, 0b110) => OpOp::Rem,
                (0b000_0001, 0b111) => OpOp::Remu,
                _ => return illegal,
            };
            Inst::Op { op, rd, rs1, rs2 }
        }
        OP_IMM_32 => {
            // 32-bit shifts take a 5-bit shift amount; bits 31:25 select the shift.
            let shamt = ((word >> 20) & 0x1f) as i32;
            let (op, imm) = match (funct3, funct7) {
                (0b000, _) => (OpImm32Op::Addiw, i_imm(word)),
                (0b001, 0b000_0000) => (OpImm32Op::Slliw, shamt),
                (0b101, 0b000_0000) => (OpImm32Op::Srliw, shamt),
                (0b101, 0b010_0000) => (OpImm32Op::Sraiw, shamt),
                _ => return illegal,
            };
            Inst::OpImm32 { op, rd, rs1, imm }
        }
        OP_32 => {
            let op = match (funct7, funct3) {
                (0b000_0000, 0b000) => Op32Op::Addw,
                (0b010_0000, 0b000) => Op32Op::Subw,
                (0b000_0000, 0b001) => Op32Op::Sllw,
                (0b000_0000, 0b101) => Op32Op::Srlw,
                (0b010_0000, 0b101) => Op32Op::Sraw,
                (0b000_0001, 0b000) => Op32Op::Mulw,
                (0b000_0001, 0b100) => Op32Op::Divw,
                (0b000_0001, 0b101) => Op32Op::Divuw,
                (0b000_0001, 0b110) => Op32Op::Remw,
                (0b000_0001, 0b111) => Op32Op::Remuw,
                _ => return illegal,
            };
            Inst::Op32 { op, rd, rs1, rs2 }
        }
        AMO => {
            let width = match funct3 {
                0b010 => AmoWidth::W,
                0b011 => AmoWidth::D,
                _ => return illegal,
            };
            let order = AmoOrder {
                aq: word & (1 << 26) != 0,
                rl: word & (1 << 25) != 0,
            };
            let amo = |op| Inst::Amo {
                op,
                width,
                order,
                rd,
                rs1,
                rs2,
            };
            match word >> 27 {
                0b00010 if rs2.is_zero() => Inst::Lr {
                    width,
                    order,
                    rd,
                    rs1,
                },
                0b00011 => Inst::Sc {
                    width,
                    order,
                    rd,
                    rs1,
                    rs2,
                },
                0b00001 => amo(AmoOp::Swap),
                0b00000 => amo(AmoOp::Add),
                0b00100 => amo(AmoOp::Xor),
                0b01100 => amo(AmoOp::And),
                0b01000 => amo(AmoOp::Or),
                0b10000 => amo(AmoOp::Min),
                0b10100 => amo(AmoOp::Max),
                0b11000 => amo(AmoOp::Minu),
                0b11100 => amo(AmoOp::Maxu),
                _ => return illegal,
            }
        }
        MISC_MEM => match funct3 {
            0b000 => decode_fence(word),
            0b001 => Inst::FenceI,
            _ => return illegal,
        },
        SYSTEM => match word {
            ECALL => Inst::Ecall,
            EBREAK => Inst::Ebreak,
            _ => return illegal,
        },
        _ => return illegal,
    };
    Ok(inst)
}

/// The all-zero parcel is permanently illegal, even with the C extension.
const fn compressed(half: u16) -> DecodeError {
    if half == 0 {
        DecodeError::Illegal { word: 0 }
    } else {
        DecodeError::Compressed { half }
    }
}

fn decode_fence(word: u32) -> Inst {
    let fm = word >> 28;
    let pred = FenceSet::from_bits((word >> 24) as u8);
    let succ = FenceSet::from_bits((word >> 20) as u8);
    if fm == 0b1000 && pred == FenceSet::RW && succ == FenceSet::RW {
        Inst::FenceTso
    } else {
        Inst::Fence { pred, succ }
    }
}

/// I-type immediate: bits 31:20, sign-extended.
const fn i_imm(word: u32) -> i32 {
    (word as i32) >> 20
}

/// S-type immediate: bits 31:25 and 11:7, sign-extended.
const fn s_imm(word: u32) -> i32 {
    (((word as i32) >> 25) << 5) | ((word >> 7) & 0x1f) as i32
}

/// B-type immediate: a multiple of 2 in [-4096, 4094].
const fn b_imm(word: u32) -> i32 {
    (((word as i32) >> 31) << 12)
        | ((word << 4) & 0x800) as i32
        | ((word >> 20) & 0x7e0) as i32
        | ((word >> 7) & 0x1e) as i32
}

/// U-type immediate: bits 31:12 in place, low 12 bits zero.
const fn u_imm(word: u32) -> i32 {
    (word & 0xffff_f000) as i32
}

/// J-type immediate: a multiple of 2 in [-1 MiB, 1 MiB - 2].
const fn j_imm(word: u32) -> i32 {
    (((word as i32) >> 31) << 20)
        | (word & 0xf_f000) as i32
        | ((word >> 9) & 0x800) as i32
        | ((word >> 20) & 0x7fe) as i32
}
