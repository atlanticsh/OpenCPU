//! RISC-V integer registers.

use core::fmt;

/// An integer register, `x0` to `x31`.
///
/// Displays with its ABI name (`zero`, `ra`, `sp`, `a0`…), as LLVM and GNU
/// disassemblers do by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Reg(u8);

const ABI_NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4",
    "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4",
    "t5", "t6",
];

impl Reg {
    pub const ZERO: Reg = Reg(0);
    pub const RA: Reg = Reg(1);
    pub const SP: Reg = Reg(2);
    pub const GP: Reg = Reg(3);
    pub const TP: Reg = Reg(4);
    pub const T0: Reg = Reg(5);
    pub const T1: Reg = Reg(6);
    pub const T2: Reg = Reg(7);
    pub const S0: Reg = Reg(8);
    pub const S1: Reg = Reg(9);
    pub const A0: Reg = Reg(10);
    pub const A1: Reg = Reg(11);
    pub const A2: Reg = Reg(12);
    pub const A3: Reg = Reg(13);
    pub const A4: Reg = Reg(14);
    pub const A5: Reg = Reg(15);
    pub const A6: Reg = Reg(16);
    pub const A7: Reg = Reg(17);
    pub const S2: Reg = Reg(18);
    pub const S3: Reg = Reg(19);
    pub const S4: Reg = Reg(20);
    pub const S5: Reg = Reg(21);
    pub const S6: Reg = Reg(22);
    pub const S7: Reg = Reg(23);
    pub const S8: Reg = Reg(24);
    pub const S9: Reg = Reg(25);
    pub const S10: Reg = Reg(26);
    pub const S11: Reg = Reg(27);
    pub const T3: Reg = Reg(28);
    pub const T4: Reg = Reg(29);
    pub const T5: Reg = Reg(30);
    pub const T6: Reg = Reg(31);

    /// Returns `x{index}`, or `None` if `index` is not below 32.
    pub const fn new(index: u8) -> Option<Reg> {
        if index < 32 { Some(Reg(index)) } else { None }
    }

    /// Takes the low 5 bits of `bits` as a register number.
    pub(crate) const fn from_field(bits: u32) -> Reg {
        Reg((bits & 0x1f) as u8)
    }

    /// The register number, 0 to 31.
    pub const fn index(self) -> u8 {
        self.0
    }

    /// `true` for `x0`, which always reads as zero and ignores writes.
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// The ABI name: `zero`, `ra`, `sp`, `a0`…
    pub const fn abi_name(self) -> &'static str {
        ABI_NAMES[self.0 as usize]
    }
}

impl fmt::Display for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.abi_name())
    }
}

/// A floating-point register, `f0` to `f31` (F and D extensions).
///
/// Displays with its ABI name (`ft0`, `fs0`, `fa0`…).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FReg(u8);

const FABI_NAMES: [&str; 32] = [
    "ft0", "ft1", "ft2", "ft3", "ft4", "ft5", "ft6", "ft7", "fs0", "fs1", "fa0", "fa1", "fa2",
    "fa3", "fa4", "fa5", "fa6", "fa7", "fs2", "fs3", "fs4", "fs5", "fs6", "fs7", "fs8", "fs9",
    "fs10", "fs11", "ft8", "ft9", "ft10", "ft11",
];

impl FReg {
    /// Returns `f{index}`, or `None` if `index` is not below 32.
    pub const fn new(index: u8) -> Option<FReg> {
        if index < 32 { Some(FReg(index)) } else { None }
    }

    /// Takes the low 5 bits of `bits` as a register number.
    pub(crate) const fn from_field(bits: u32) -> FReg {
        FReg((bits & 0x1f) as u8)
    }

    /// The register number, 0 to 31.
    pub const fn index(self) -> u8 {
        self.0
    }

    /// The ABI name: `ft0`, `fs0`, `fa0`…
    pub const fn abi_name(self) -> &'static str {
        FABI_NAMES[self.0 as usize]
    }
}

impl fmt::Display for FReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.abi_name())
    }
}
