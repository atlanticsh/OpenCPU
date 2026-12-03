//! Decoded RISC-V instructions.
//!
//! Instructions are grouped by encoding format so that a lifter can handle a
//! whole family (all loads, all register-register ALU operations…) in one
//! match arm. Immediates are stored already sign-extended and, for jumps and
//! branches, as byte offsets relative to the instruction's own address.

use crate::{FReg, Reg};

/// A decoded RV64 instruction (I, M, A, F, D, C, Zicsr, Zifencei). Compressed
/// instructions decode to the base instruction they expand to.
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
    /// Load-reserved (A): `rd = sext(mem[rs1])` and reserve the address.
    Lr {
        width: AmoWidth,
        order: AmoOrder,
        rd: Reg,
        rs1: Reg,
    },
    /// Store-conditional (A): store `rs2` at `rs1` if the reservation still
    /// holds; `rd` = 0 on success, 1 on failure.
    Sc {
        width: AmoWidth,
        order: AmoOrder,
        rd: Reg,
        rs1: Reg,
        rs2: Reg,
    },
    /// Floating-point load (`flw`, `fld`).
    FLoad {
        fmt: FFmt,
        rd: FReg,
        rs1: Reg,
        offset: i32,
    },
    /// Floating-point store (`fsw`, `fsd`).
    FStore {
        fmt: FFmt,
        rs1: Reg,
        rs2: FReg,
        offset: i32,
    },
    /// Fused multiply-add: `rd = ±(rs1 × rs2) ± rs3`, rounded once.
    FMulAdd {
        op: FmaOp,
        fmt: FFmt,
        rm: RoundingMode,
        rd: FReg,
        rs1: FReg,
        rs2: FReg,
        rs3: FReg,
    },
    /// `fadd`, `fsub`, `fmul`, `fdiv`.
    FArith {
        op: FArithOp,
        fmt: FFmt,
        rm: RoundingMode,
        rd: FReg,
        rs1: FReg,
        rs2: FReg,
    },
    /// Square root.
    FSqrt {
        fmt: FFmt,
        rm: RoundingMode,
        rd: FReg,
        rs1: FReg,
    },
    /// Sign injection: `rs1`'s magnitude with a sign from `rs2`.
    FSgnj {
        op: FSgnjOp,
        fmt: FFmt,
        rd: FReg,
        rs1: FReg,
        rs2: FReg,
    },
    /// `fmin`, `fmax` (IEEE 754-2019 minimumNumber / maximumNumber).
    FMinMax {
        op: FMinMaxOp,
        fmt: FFmt,
        rd: FReg,
        rs1: FReg,
        rs2: FReg,
    },
    /// Comparison into an integer register: `rd = (rs1 op rs2) ? 1 : 0`.
    FCmp {
        op: FCmpOp,
        fmt: FFmt,
        rd: Reg,
        rs1: FReg,
        rs2: FReg,
    },
    /// Classification bits of `rs1` into an integer register.
    FClass { fmt: FFmt, rd: Reg, rs1: FReg },
    /// Float to integer: `fcvt.{w,wu,l,lu}.{s,d}`.
    FCvtToInt {
        fmt: FFmt,
        int: IntFmt,
        rm: RoundingMode,
        rd: Reg,
        rs1: FReg,
    },
    /// Integer to float: `fcvt.{s,d}.{w,wu,l,lu}`.
    FCvtFromInt {
        fmt: FFmt,
        int: IntFmt,
        rm: RoundingMode,
        rd: FReg,
        rs1: Reg,
    },
    /// Between formats: `fcvt.s.d` (`to` = S) and `fcvt.d.s` (`to` = D).
    FCvtFmt {
        to: FFmt,
        rm: RoundingMode,
        rd: FReg,
        rs1: FReg,
    },
    /// Raw bits to an integer register: `fmv.x.w`, `fmv.x.d`.
    FMvToInt { fmt: FFmt, rd: Reg, rs1: FReg },
    /// Raw bits from an integer register: `fmv.w.x`, `fmv.d.x`.
    FMvFromInt { fmt: FFmt, rd: FReg, rs1: Reg },
    /// Control and status register access (Zicsr): `rd = csr; csr = op(csr, src)`.
    Csr {
        op: CsrOp,
        rd: Reg,
        csr: u16,
        src: CsrSrc,
    },
    /// Atomic memory operation (A): `rd = sext(mem[rs1]); mem[rs1] = op(mem[rs1], rs2)`.
    Amo {
        op: AmoOp,
        width: AmoWidth,
        order: AmoOrder,
        rd: Reg,
        rs1: Reg,
        rs2: Reg,
    },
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
            Inst::Lr { width, .. } => match width {
                AmoWidth::W => "lr.w",
                AmoWidth::D => "lr.d",
            },
            Inst::Sc { width, .. } => match width {
                AmoWidth::W => "sc.w",
                AmoWidth::D => "sc.d",
            },
            Inst::Amo { op, width, .. } => op.with_width(*width),
            Inst::FLoad { fmt, .. } => fmt.pick("flw", "fld"),
            Inst::FStore { fmt, .. } => fmt.pick("fsw", "fsd"),
            Inst::FMulAdd { op, fmt, .. } => match op {
                FmaOp::Madd => fmt.pick("fmadd.s", "fmadd.d"),
                FmaOp::Msub => fmt.pick("fmsub.s", "fmsub.d"),
                FmaOp::Nmsub => fmt.pick("fnmsub.s", "fnmsub.d"),
                FmaOp::Nmadd => fmt.pick("fnmadd.s", "fnmadd.d"),
            },
            Inst::FArith { op, fmt, .. } => match op {
                FArithOp::Add => fmt.pick("fadd.s", "fadd.d"),
                FArithOp::Sub => fmt.pick("fsub.s", "fsub.d"),
                FArithOp::Mul => fmt.pick("fmul.s", "fmul.d"),
                FArithOp::Div => fmt.pick("fdiv.s", "fdiv.d"),
            },
            Inst::FSqrt { fmt, .. } => fmt.pick("fsqrt.s", "fsqrt.d"),
            Inst::FSgnj { op, fmt, .. } => match op {
                FSgnjOp::J => fmt.pick("fsgnj.s", "fsgnj.d"),
                FSgnjOp::JN => fmt.pick("fsgnjn.s", "fsgnjn.d"),
                FSgnjOp::JX => fmt.pick("fsgnjx.s", "fsgnjx.d"),
            },
            Inst::FMinMax { op, fmt, .. } => match op {
                FMinMaxOp::Min => fmt.pick("fmin.s", "fmin.d"),
                FMinMaxOp::Max => fmt.pick("fmax.s", "fmax.d"),
            },
            Inst::FCmp { op, fmt, .. } => match op {
                FCmpOp::Eq => fmt.pick("feq.s", "feq.d"),
                FCmpOp::Lt => fmt.pick("flt.s", "flt.d"),
                FCmpOp::Le => fmt.pick("fle.s", "fle.d"),
            },
            Inst::FClass { fmt, .. } => fmt.pick("fclass.s", "fclass.d"),
            Inst::FCvtToInt { fmt, int, .. } => match int {
                IntFmt::W => fmt.pick("fcvt.w.s", "fcvt.w.d"),
                IntFmt::Wu => fmt.pick("fcvt.wu.s", "fcvt.wu.d"),
                IntFmt::L => fmt.pick("fcvt.l.s", "fcvt.l.d"),
                IntFmt::Lu => fmt.pick("fcvt.lu.s", "fcvt.lu.d"),
            },
            Inst::FCvtFromInt { fmt, int, .. } => match int {
                IntFmt::W => fmt.pick("fcvt.s.w", "fcvt.d.w"),
                IntFmt::Wu => fmt.pick("fcvt.s.wu", "fcvt.d.wu"),
                IntFmt::L => fmt.pick("fcvt.s.l", "fcvt.d.l"),
                IntFmt::Lu => fmt.pick("fcvt.s.lu", "fcvt.d.lu"),
            },
            Inst::FCvtFmt { to, .. } => to.pick("fcvt.s.d", "fcvt.d.s"),
            Inst::FMvToInt { fmt, .. } => fmt.pick("fmv.x.w", "fmv.x.d"),
            Inst::FMvFromInt { fmt, .. } => fmt.pick("fmv.w.x", "fmv.d.x"),
            Inst::Csr { op, src, .. } => match (op, src) {
                (CsrOp::Rw, CsrSrc::Reg(_)) => "csrrw",
                (CsrOp::Rs, CsrSrc::Reg(_)) => "csrrs",
                (CsrOp::Rc, CsrSrc::Reg(_)) => "csrrc",
                (CsrOp::Rw, CsrSrc::Imm(_)) => "csrrwi",
                (CsrOp::Rs, CsrSrc::Imm(_)) => "csrrsi",
                (CsrOp::Rc, CsrSrc::Imm(_)) => "csrrci",
            },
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
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $mnemonic:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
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
        Mul => "mul",
        Mulh => "mulh",
        Mulhsu => "mulhsu",
        Mulhu => "mulhu",
        Div => "div",
        Divu => "divu",
        Rem => "rem",
        Remu => "remu",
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
        Mulw => "mulw",
        Divw => "divw",
        Divuw => "divuw",
        Remw => "remw",
        Remuw => "remuw",
    }
}

op_enum! {
    /// Width of an atomic memory operation.
    AmoWidth {
        W => "w",
        D => "d",
    }
}

impl AmoWidth {
    /// Access size in bytes.
    pub const fn size(self) -> u8 {
        match self {
            AmoWidth::W => 4,
            AmoWidth::D => 8,
        }
    }
}

op_enum! {
    /// Atomic read-modify-write operations (A extension).
    AmoOp {
        Swap => "amoswap",
        Add => "amoadd",
        Xor => "amoxor",
        And => "amoand",
        Or => "amoor",
        Min => "amomin",
        Max => "amomax",
        Minu => "amominu",
        Maxu => "amomaxu",
    }
}

impl AmoOp {
    /// The mnemonic with its width, without ordering suffix (`amoadd.w`).
    pub const fn with_width(self, width: AmoWidth) -> &'static str {
        use AmoWidth::{D, W};
        match (self, width) {
            (AmoOp::Swap, W) => "amoswap.w",
            (AmoOp::Swap, D) => "amoswap.d",
            (AmoOp::Add, W) => "amoadd.w",
            (AmoOp::Add, D) => "amoadd.d",
            (AmoOp::Xor, W) => "amoxor.w",
            (AmoOp::Xor, D) => "amoxor.d",
            (AmoOp::And, W) => "amoand.w",
            (AmoOp::And, D) => "amoand.d",
            (AmoOp::Or, W) => "amoor.w",
            (AmoOp::Or, D) => "amoor.d",
            (AmoOp::Min, W) => "amomin.w",
            (AmoOp::Min, D) => "amomin.d",
            (AmoOp::Max, W) => "amomax.w",
            (AmoOp::Max, D) => "amomax.d",
            (AmoOp::Minu, W) => "amominu.w",
            (AmoOp::Minu, D) => "amominu.d",
            (AmoOp::Maxu, W) => "amomaxu.w",
            (AmoOp::Maxu, D) => "amomaxu.d",
        }
    }
}

/// The ordering bits of an atomic instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AmoOrder {
    /// Acquire: later accesses cannot be observed before this one.
    pub aq: bool,
    /// Release: earlier accesses are observed before this one.
    pub rl: bool,
}

impl AmoOrder {
    /// The mnemonic suffix: `""`, `".aq"`, `".rl"` or `".aqrl"`.
    pub const fn suffix(self) -> &'static str {
        match (self.aq, self.rl) {
            (false, false) => "",
            (true, false) => ".aq",
            (false, true) => ".rl",
            (true, true) => ".aqrl",
        }
    }
}

op_enum! {
    /// Floating-point format: single (32-bit) or double (64-bit) precision.
    FFmt {
        S => "s",
        D => "d",
    }
}

impl FFmt {
    /// `single` for S, `double` for D.
    pub const fn pick(self, single: &'static str, double: &'static str) -> &'static str {
        match self {
            FFmt::S => single,
            FFmt::D => double,
        }
    }

    /// Size in bytes.
    pub const fn size(self) -> u8 {
        match self {
            FFmt::S => 4,
            FFmt::D => 8,
        }
    }
}

op_enum! {
    /// Rounding mode of a floating-point instruction. `Dyn` uses the one in
    /// the `frm` CSR.
    RoundingMode {
        Rne => "rne",
        Rtz => "rtz",
        Rdn => "rdn",
        Rup => "rup",
        Rmm => "rmm",
        Dyn => "dyn",
    }
}

impl RoundingMode {
    /// The 3-bit `rm` field value (0-4, 7 for `Dyn`).
    pub const fn bits(self) -> u8 {
        match self {
            RoundingMode::Rne => 0,
            RoundingMode::Rtz => 1,
            RoundingMode::Rdn => 2,
            RoundingMode::Rup => 3,
            RoundingMode::Rmm => 4,
            RoundingMode::Dyn => 7,
        }
    }
}

op_enum! {
    /// Fused multiply-add variants.
    FmaOp {
        /// `rs1 × rs2 + rs3`
        Madd => "fmadd",
        /// `rs1 × rs2 − rs3`
        Msub => "fmsub",
        /// `−(rs1 × rs2) + rs3`
        Nmsub => "fnmsub",
        /// `−(rs1 × rs2) − rs3`
        Nmadd => "fnmadd",
    }
}

op_enum! {
    /// Rounded floating-point arithmetic.
    FArithOp {
        Add => "fadd",
        Sub => "fsub",
        Mul => "fmul",
        Div => "fdiv",
    }
}

op_enum! {
    /// Sign injection: the sign of `rs2` (J), its opposite (JN), or the
    /// exclusive or of both signs (JX).
    FSgnjOp {
        J => "fsgnj",
        JN => "fsgnjn",
        JX => "fsgnjx",
    }
}

op_enum! {
    /// Minimum and maximum.
    FMinMaxOp {
        Min => "fmin",
        Max => "fmax",
    }
}

op_enum! {
    /// Floating-point comparisons.
    FCmpOp {
        Eq => "feq",
        Lt => "flt",
        Le => "fle",
    }
}

op_enum! {
    /// Integer formats of conversions: 32/64-bit, signed/unsigned.
    IntFmt {
        W => "w",
        Wu => "wu",
        L => "l",
        Lu => "lu",
    }
}

op_enum! {
    /// CSR read-modify-write operations: write, set bits, clear bits.
    CsrOp {
        Rw => "csrrw",
        Rs => "csrrs",
        Rc => "csrrc",
    }
}

/// The source operand of a CSR instruction: a register or a 5-bit immediate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CsrSrc {
    Reg(Reg),
    Imm(u8),
}

/// Well-known CSR numbers.
pub mod csr {
    pub const FFLAGS: u16 = 0x001;
    pub const FRM: u16 = 0x002;
    pub const FCSR: u16 = 0x003;
    pub const CYCLE: u16 = 0xc00;
    pub const TIME: u16 = 0xc01;
    pub const INSTRET: u16 = 0xc02;

    /// The name of a CSR this decoder knows, as disassemblers print it.
    pub const fn name(csr: u16) -> Option<&'static str> {
        match csr {
            FFLAGS => Some("fflags"),
            FRM => Some("frm"),
            FCSR => Some("fcsr"),
            CYCLE => Some("cycle"),
            TIME => Some("time"),
            INSTRET => Some("instret"),
            _ => None,
        }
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
