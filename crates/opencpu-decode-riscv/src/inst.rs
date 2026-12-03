//! Decoded RISC-V instructions.
//!
//! Instructions are grouped by encoding format so that a lifter can handle a
//! whole family (all loads, all register-register ALU operations…) in one
//! match arm. Immediates are stored already sign-extended and, for jumps and
//! branches, as byte offsets relative to the instruction's own address.

use crate::Reg;

/// A decoded RV64I (+ Zifencei) instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Inst {
    /// `rd = sext(imm)`. `imm` holds the full value with the low 12 bits zero.
    Lui { rd: Reg, imm: i32 },
    /// `rd = pc + sext(imm)`. `imm` holds the full value with the low 12 bits zero.
    Auipc { rd: Reg, imm: i32 },
    /// `rd = pc + 4; pc += offset`.
    Jal { rd: Reg, offset: i32 },
    /// `t = (rs1 + offset) & !1; rd = pc + 4; pc = t`.
    Jalr { rd: Reg, rs1: Reg, offset: i32 },
    /// `if cond(rs1, rs2) { pc += offset }`.
    Branch {
        op: BranchOp,
        rs1: Reg,
        rs2: Reg,
        offset: i32,
    },
    /// `rd = ext(mem[rs1 + offset])`.
    Load {
        op: LoadOp,
        rd: Reg,
        rs1: Reg,
        offset: i32,
    },
    /// `mem[rs1 + offset] = trunc(rs2)`.
    Store {
        op: StoreOp,
        rs1: Reg,
        rs2: Reg,
        offset: i32,
    },
    /// 64-bit ALU operation with an immediate. For shifts, `imm` is the shift amount (0..=63).
    OpImm {
        op: OpImmOp,
        rd: Reg,
        rs1: Reg,
        imm: i32,
    },
    /// 64-bit register-register ALU operation.
    Op {
        op: OpOp,
        rd: Reg,
        rs1: Reg,
        rs2: Reg,
    },
    /// 32-bit ALU operation with an immediate; the result is sign-extended to 64
    /// bits. For shifts, `imm` is the shift amount (0..=31).
    OpImm32 {
        op: OpImm32Op,
        rd: Reg,
        rs1: Reg,
        imm: i32,
    },
    /// 32-bit register-register ALU operation; the result is sign-extended to 64 bits.
    Op32 {
        op: Op32Op,
        rd: Reg,
        rs1: Reg,
        rs2: Reg,
    },
    /// Memory ordering fence. Reserved `fm` values decode as a normal fence, and
    /// the reserved `rd`/`rs1` fields are ignored, as the specification requires.
    Fence { pred: FenceSet, succ: FenceSet },
    /// `fence.tso`: orders loads and stores with total store order semantics.
    FenceTso,
    /// `fence.i` (Zifencei): synchronizes instruction fetch with prior stores.
    FenceI,
    /// Environment call (system call).
    Ecall,
    /// Breakpoint.
    Ebreak,
}

impl Inst {
    /// The instruction's mnemonic, without aliases (`addi`, never `li` or `mv`).
    pub const fn mnemonic(&self) -> &'static str {
        match self {
            Inst::Lui { .. } => "lui",
            Inst::Auipc { .. } => "auipc",
            Inst::Jal { .. } => "jal",
            Inst::Jalr { .. } => "jalr",
            Inst::Branch { op, .. } => op.mnemonic(),
            Inst::Load { op, .. } => op.mnemonic(),
            Inst::Store { op, .. } => op.mnemonic(),
            Inst::OpImm { op, .. } => op.mnemonic(),
            Inst::Op { op, .. } => op.mnemonic(),
            Inst::OpImm32 { op, .. } => op.mnemonic(),
            Inst::Op32 { op, .. } => op.mnemonic(),
            Inst::Fence { .. } => "fence",
            Inst::FenceTso => "fence.tso",
            Inst::FenceI => "fence.i",
            Inst::Ecall => "ecall",
            Inst::Ebreak => "ebreak",
        }
    }

    /// `true` if a translation block must end after this instruction: it may
    /// change the program counter (jumps, branches), hand control to the runtime
    /// (`ecall`, `ebreak`), or invalidate translated code (`fence.i`).
    pub const fn ends_block(&self) -> bool {
        matches!(
            self,
            Inst::Jal { .. }
                | Inst::Jalr { .. }
                | Inst::Branch { .. }
                | Inst::Ecall
                | Inst::Ebreak
                | Inst::FenceI
        )
    }
}

macro_rules! op_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $mnemonic:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            /// The instruction's mnemonic.
            pub const fn mnemonic(self) -> &'static str {
                match self {
                    $($name::$variant => $mnemonic),+
                }
            }
        }
    };
}

op_enum! {
    /// Conditional branch comparisons.
    BranchOp {
        Beq => "beq",
        Bne => "bne",
        Blt => "blt",
        Bge => "bge",
        Bltu => "bltu",
        Bgeu => "bgeu",
    }
}

op_enum! {
    /// Loads, by width and extension.
    LoadOp {
        Lb => "lb",
        Lh => "lh",
        Lw => "lw",
        Ld => "ld",
        Lbu => "lbu",
        Lhu => "lhu",
        Lwu => "lwu",
    }
}

impl LoadOp {
    /// Access size in bytes.
    pub const fn size(self) -> u8 {
        match self {
            LoadOp::Lb | LoadOp::Lbu => 1,
            LoadOp::Lh | LoadOp::Lhu => 2,
            LoadOp::Lw | LoadOp::Lwu => 4,
            LoadOp::Ld => 8,
        }
    }

    /// `true` if the loaded value is sign-extended to 64 bits.
    pub const fn is_signed(self) -> bool {
        matches!(self, LoadOp::Lb | LoadOp::Lh | LoadOp::Lw | LoadOp::Ld)
    }
}

op_enum! {
    /// Stores, by width.
    StoreOp {
        Sb => "sb",
        Sh => "sh",
        Sw => "sw",
        Sd => "sd",
    }
}

impl StoreOp {
    /// Access size in bytes.
    pub const fn size(self) -> u8 {
        match self {
            StoreOp::Sb => 1,
            StoreOp::Sh => 2,
            StoreOp::Sw => 4,
            StoreOp::Sd => 8,
        }
    }
}

op_enum! {
    /// 64-bit ALU operations with an immediate (OP-IMM).
    OpImmOp {
        Addi => "addi",
        Slti => "slti",
        Sltiu => "sltiu",
        Xori => "xori",
        Ori => "ori",
        Andi => "andi",
        Slli => "slli",
        Srli => "srli",
        Srai => "srai",
    }
}

op_enum! {
    /// 64-bit register-register ALU operations (OP).
    OpOp {
        Add => "add",
        Sub => "sub",
        Sll => "sll",
        Slt => "slt",
        Sltu => "sltu",
        Xor => "xor",
        Srl => "srl",
        Sra => "sra",
        Or => "or",
        And => "and",
    }
}

op_enum! {
    /// 32-bit ALU operations with an immediate (OP-IMM-32).
    OpImm32Op {
        Addiw => "addiw",
        Slliw => "slliw",
        Srliw => "srliw",
        Sraiw => "sraiw",
    }
}

op_enum! {
    /// 32-bit register-register ALU operations (OP-32).
    Op32Op {
        Addw => "addw",
        Subw => "subw",
        Sllw => "sllw",
        Srlw => "srlw",
        Sraw => "sraw",
    }
}

/// The predecessor or successor set of a `fence`: any combination of device
/// input (`i`), device output (`o`), memory reads (`r`) and memory writes (`w`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FenceSet(u8);

impl FenceSet {
    pub const NONE: FenceSet = FenceSet(0);
    pub const W: FenceSet = FenceSet(0b0001);
    pub const R: FenceSet = FenceSet(0b0010);
    pub const O: FenceSet = FenceSet(0b0100);
    pub const I: FenceSet = FenceSet(0b1000);
    pub const RW: FenceSet = FenceSet(0b0011);
    pub const IORW: FenceSet = FenceSet(0b1111);

    /// Takes the low 4 bits as `i`, `o`, `r`, `w` (from most to least significant).
    pub const fn from_bits(bits: u8) -> FenceSet {
        FenceSet(bits & 0xf)
    }

    /// The 4-bit field value.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// `true` if every access kind in `other` is also in `self`.
    pub const fn contains(self, other: FenceSet) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}
