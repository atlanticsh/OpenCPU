//! Operations and terminators.

use crate::{RegId, Type, Value};

/// An operation inside a block. Operations that produce a value are stored in
/// a [`Stmt`](crate::Stmt) together with the value they define.
///
/// Every operation's semantics is fully defined by the IR, independent of the
/// guest and of the host, with two documented exceptions: division
/// preconditions ([`BinaryOp::SDiv`]) and memory faults ([`Op::Load`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Op {
    /// A constant. `bits` holds the value in the low bits of the type's width;
    /// higher bits are zero. `Bool` constants are 0 or 1.
    Const { ty: Type, bits: u128 },
    /// Reads `ty` bytes of guest register `reg`, starting `offset` bytes from its
    /// least significant byte. Sub-registers (x86 `AH` = offset 1, size 1) are
    /// expressed with `offset`.
    ReadReg { reg: RegId, offset: u8, ty: Type },
    /// Writes `value` into guest register `reg` at byte `offset`, leaving the
    /// register's other bytes unchanged. Zeroing or sign-extending the rest of
    /// the register (x86 32-bit writes, RV64 `*w` instructions) is done by the
    /// lifter with [`ConvertOp`] before a full-width write.
    WriteReg {
        reg: RegId,
        offset: u8,
        value: Value,
    },
    /// A one-operand integer operation. The result has the operand's type.
    Unary { op: UnaryOp, arg: Value },
    /// A two-operand integer operation. The result has `lhs`'s type.
    Binary {
        op: BinaryOp,
        lhs: Value,
        rhs: Value,
    },
    /// Integer comparison of two values of the same type. The result is `Bool`.
    Cmp { cond: IntCC, lhs: Value, rhs: Value },
    /// `if cond { if_true } else { if_false }`. Both operands are evaluated.
    Select {
        cond: Value,
        if_true: Value,
        if_false: Value,
    },
    /// Changes an integer's width. The result has type `to`.
    Convert { op: ConvertOp, arg: Value, to: Type },
    /// Loads `ty` bytes from the guest address `addr` (an `i64`).
    ///
    /// Any load or store may fault (unmapped page, protection). The fault is
    /// precise: it is reported at the guest instruction that contains the
    /// access, with the effects of earlier guest instructions completed and none
    /// of its own.
    Load {
        ty: Type,
        addr: Value,
        flags: MemFlags,
    },
    /// Stores `value` at the guest address `addr` (an `i64`). May fault like
    /// [`Op::Load`].
    Store {
        addr: Value,
        value: Value,
        flags: MemFlags,
    },
    /// Orders memory accesses before and after it.
    Fence(FenceKind),
    /// Atomically reads `ty` bytes at `addr`, combines them with `value` by
    /// `op` and writes the result back. Defines the value read (the old one).
    /// May fault like [`Op::Load`].
    AtomicRmw {
        op: AtomicRmwOp,
        ty: Type,
        addr: Value,
        value: Value,
        flags: MemFlags,
        order: MemOrder,
    },
    /// A floating-point operation with IEEE 754 semantics, exact rounding in
    /// the mode `rm` and exception flags. Floating-point values are carried
    /// as their bit patterns in integers (`i32` for single precision, `i64`
    /// for double); see [`FloatOp`] for each operation's operands and
    /// result.
    ///
    /// The result is an `i128`: the value in the low 64 bits (zero-extended),
    /// and the exception flags it raised in bits 64 to 68 ([`FloatFlags`]).
    /// `rm` is an `i8` holding a [`RoundingMode`] number.
    Float {
        op: FloatOp,
        fmt: FloatFormat,
        args: [Value; 3],
        rm: Value,
    },
    /// Atomically reads `ty` bytes at `addr` and, if they equal `expected`,
    /// writes `new`. Defines the value read; the exchange happened if it equals
    /// `expected`. May fault like [`Op::Load`].
    AtomicCas {
        ty: Type,
        addr: Value,
        expected: Value,
        new: Value,
        flags: MemFlags,
        order: MemOrder,
    },
    /// Raises the guest exception `kind` at the current guest instruction if
    /// `cond` is true, as a precise exception.
    TrapIf { cond: Value, kind: TrapKind },
}

impl Op {
    /// The operation's name in the text format.
    pub const fn name(&self) -> &'static str {
        match self {
            Op::Const { .. } => "const",
            Op::ReadReg { .. } => "read_reg",
            Op::WriteReg { .. } => "write_reg",
            Op::Unary { op, .. } => op.name(),
            Op::Binary { op, .. } => op.name(),
            Op::Cmp { .. } => "cmp",
            Op::Select { .. } => "select",
            Op::Convert { op, .. } => op.name(),
            Op::Load { .. } => "load",
            Op::Store { .. } => "store",
            Op::Fence(_) => "fence",
            Op::AtomicRmw { .. } => "atomic_rmw",
            Op::Float { op, .. } => op.name(),
            Op::AtomicCas { .. } => "atomic_cas",
            Op::TrapIf { .. } => "trap_if",
        }
    }

    /// `true` if the operation defines a value.
    pub const fn has_result(&self) -> bool {
        !matches!(
            self,
            Op::WriteReg { .. } | Op::Store { .. } | Op::Fence(_) | Op::TrapIf { .. }
        )
    }

    /// Calls `f` with every value the operation reads, in operand order.
    pub fn for_each_arg(&self, mut f: impl FnMut(Value)) {
        match *self {
            Op::Const { .. } | Op::ReadReg { .. } | Op::Fence(_) => {}
            Op::WriteReg { value, .. } => f(value),
            Op::Unary { arg, .. } | Op::Convert { arg, .. } => f(arg),
            Op::Binary { lhs, rhs, .. } | Op::Cmp { lhs, rhs, .. } => {
                f(lhs);
                f(rhs);
            }
            Op::Select {
                cond,
                if_true,
                if_false,
            } => {
                f(cond);
                f(if_true);
                f(if_false);
            }
            Op::Load { addr, .. } => f(addr),
            Op::Store { addr, value, .. } => {
                f(addr);
                f(value);
            }
            Op::TrapIf { cond, .. } => f(cond),
            Op::Float { op, args, rm, .. } => {
                for arg in &args[..op.arity()] {
                    f(*arg);
                }
                f(rm);
            }
            Op::AtomicRmw { addr, value, .. } => {
                f(addr);
                f(value);
            }
            Op::AtomicCas {
                addr,
                expected,
                new,
                ..
            } => {
                f(addr);
                f(expected);
                f(new);
            }
        }
    }
}

macro_rules! named_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// The name in the text format.
            pub const fn name(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }
        }
    };
}

named_enum! {
    /// One-operand integer operations.
    UnaryOp {
        /// Bitwise not. Also valid on `Bool`.
        Not => "not",
        /// Two's complement negation.
        Neg => "neg",
        /// Count of leading zero bits (the width for 0).
        Clz => "clz",
        /// Count of trailing zero bits (the width for 0).
        Ctz => "ctz",
        /// Count of one bits.
        Popcnt => "popcnt",
        /// Byte swap. Not valid on `i8`.
        Bswap => "bswap",
    }
}

named_enum! {
    /// Two-operand integer operations. Both operands have the same type, except
    /// for shifts and rotations, whose amount may be any integer type.
    BinaryOp {
        /// Wrapping addition.
        Add => "add",
        /// Wrapping subtraction.
        Sub => "sub",
        /// Wrapping multiplication (the low half of the product).
        Mul => "mul",
        /// High half of the product of two signed operands.
        SMulHi => "smulhi",
        /// High half of the product of two unsigned operands.
        UMulHi => "umulhi",
        /// High half of the product of a signed `lhs` and an unsigned `rhs`
        /// (RISC-V `mulhsu`).
        SUMulHi => "sumulhi",
        /// Signed division, rounding toward zero.
        ///
        /// Precondition for all four divisions: the divisor is not zero, and
        /// signed divisions are not `MIN / -1`. Guests define these cases
        /// differently (x86 raises an exception, RISC-V and ARM return fixed
        /// values), so the lifter must rule them out with [`Op::Select`] or
        /// [`Op::TrapIf`]. Backends may trap when it is violated.
        SDiv => "sdiv",
        /// Unsigned division. See [`BinaryOp::SDiv`] for the precondition.
        UDiv => "udiv",
        /// Signed remainder, with the sign of the dividend. See [`BinaryOp::SDiv`].
        SRem => "srem",
        /// Unsigned remainder. See [`BinaryOp::SDiv`].
        URem => "urem",
        /// Bitwise and. Also valid on `Bool`.
        And => "and",
        /// Bitwise or. Also valid on `Bool`.
        Or => "or",
        /// Bitwise exclusive or. Also valid on `Bool`.
        Xor => "xor",
        /// Shift left. The amount is taken modulo the width of `lhs`.
        Shl => "shl",
        /// Logical shift right. The amount is taken modulo the width of `lhs`.
        UShr => "ushr",
        /// Arithmetic shift right. The amount is taken modulo the width of `lhs`.
        SShr => "sshr",
        /// Rotate left. The amount is taken modulo the width of `lhs`.
        Rotl => "rotl",
        /// Rotate right. The amount is taken modulo the width of `lhs`.
        Rotr => "rotr",
    }
}

impl BinaryOp {
    /// `true` for operations whose `rhs` is a shift or rotation amount.
    pub const fn is_shift(self) -> bool {
        matches!(
            self,
            BinaryOp::Shl | BinaryOp::UShr | BinaryOp::SShr | BinaryOp::Rotl | BinaryOp::Rotr
        )
    }

    /// `true` for operations also defined on `Bool`.
    pub const fn accepts_bool(self) -> bool {
        matches!(self, BinaryOp::And | BinaryOp::Or | BinaryOp::Xor)
    }
}

named_enum! {
    /// Integer comparison conditions.
    IntCC {
        Eq => "eq",
        Ne => "ne",
        SLt => "slt",
        SLe => "sle",
        SGt => "sgt",
        SGe => "sge",
        ULt => "ult",
        ULe => "ule",
        UGt => "ugt",
        UGe => "uge",
    }
}

named_enum! {
    /// Width conversions between integer types.
    ConvertOp {
        /// Zero-extends to a wider type. Also converts `Bool` to an integer (0 or 1).
        Zext => "zext",
        /// Sign-extends to a wider type.
        Sext => "sext",
        /// Keeps the low bits, to a narrower type.
        Trunc => "trunc",
    }
}

named_enum! {
    /// Byte order of a memory access.
    Endian {
        Little => "le",
        Big => "be",
    }
}

/// How a memory access is performed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MemFlags {
    /// Byte order of the access.
    pub endian: Endian,
    /// Alignment of the address, in bytes, that the guest guarantees (a power
    /// of two). 1 means no guarantee. Backends may use it to pick faster
    /// instructions; it never makes an access fault.
    pub align: u8,
}

impl MemFlags {
    /// Little-endian with no alignment guarantee.
    pub const LITTLE: MemFlags = MemFlags {
        endian: Endian::Little,
        align: 1,
    };
}

named_enum! {
    /// Read-modify-write operations of [`Op::AtomicRmw`].
    AtomicRmwOp {
        /// Store `value`.
        Xchg => "xchg",
        Add => "add",
        Sub => "sub",
        And => "and",
        Or => "or",
        Xor => "xor",
        /// Signed minimum.
        SMin => "smin",
        /// Signed maximum.
        SMax => "smax",
        /// Unsigned minimum.
        UMin => "umin",
        /// Unsigned maximum.
        UMax => "umax",
    }
}

named_enum! {
    /// Floating-point formats.
    FloatFormat {
        /// IEEE 754 binary32, carried in an `i32`.
        F32 => "f32",
        /// IEEE 754 binary64, carried in an `i64`.
        F64 => "f64",
    }
}

impl FloatFormat {
    /// The integer type that carries values of this format.
    pub const fn carrier(self) -> Type {
        match self {
            FloatFormat::F32 => Type::I32,
            FloatFormat::F64 => Type::I64,
        }
    }
}

named_enum! {
    /// IEEE 754 rounding modes, by the number [`Op::Float`]'s `rm` holds
    /// (the RISC-V `frm` encoding).
    RoundingMode {
        /// 0: to nearest, ties to even.
        NearestEven => "rne",
        /// 1: toward zero.
        TowardZero => "rtz",
        /// 2: toward −∞.
        Down => "rdn",
        /// 3: toward +∞.
        Up => "rup",
        /// 4: to nearest, ties away from zero.
        NearestAway => "rmm",
    }
}

impl RoundingMode {
    /// The mode for an `rm` number, if it is one.
    pub const fn from_number(n: u8) -> Option<RoundingMode> {
        Some(match n {
            0 => RoundingMode::NearestEven,
            1 => RoundingMode::TowardZero,
            2 => RoundingMode::Down,
            3 => RoundingMode::Up,
            4 => RoundingMode::NearestAway,
            _ => return None,
        })
    }
}

/// The IEEE 754 exception flags in an [`Op::Float`] result (bits 64-68),
/// in the order RISC-V's `fflags` uses.
pub struct FloatFlags;

impl FloatFlags {
    /// Inexact.
    pub const NX: u8 = 1;
    /// Underflow (tininess detected after rounding).
    pub const UF: u8 = 2;
    /// Overflow.
    pub const OF: u8 = 4;
    /// Division by zero.
    pub const DZ: u8 = 8;
    /// Invalid operation.
    pub const NV: u8 = 16;
}

named_enum! {
    /// Operations of [`Op::Float`].
    ///
    /// Floating-point operands have the operation's format (as `i32` or
    /// `i64` bits). NaN results are always the canonical quiet NaN
    /// (`0x7fc00000`, `0x7ff8000000000000`), and signaling NaN operands
    /// raise the invalid flag, as RISC-V and ARM (default-NaN mode) define.
    FloatOp {
        Add => "fadd",
        Sub => "fsub",
        Mul => "fmul",
        Div => "fdiv",
        /// One operand.
        Sqrt => "fsqrt",
        /// `a × b + c`, rounded once.
        MulAdd => "fmuladd",
        /// `a × b − c`.
        MulSub => "fmulsub",
        /// `−(a × b) + c`.
        NegMulSub => "fnegmulsub",
        /// `−(a × b) − c`.
        NegMulAdd => "fnegmuladd",
        /// IEEE 754-2019 minimumNumber: a NaN operand is ignored, −0 < +0.
        Min => "fmin",
        /// IEEE 754-2019 maximumNumber.
        Max => "fmax",
        /// Quiet equality: 1 or 0. Only signaling NaNs raise invalid.
        Eq => "feq",
        /// Signaling less-than: any NaN raises invalid.
        Lt => "flt",
        /// Signaling less-or-equal.
        Le => "fle",
        /// To a signed 32-bit integer (result sign-extended to 64 bits),
        /// rounded by `rm`. Out of range or NaN raises invalid and
        /// saturates; NaN gives the maximum.
        ToI32 => "fcvt_i32",
        /// To an unsigned 32-bit integer (result sign-extended to 64 bits).
        ToU32 => "fcvt_u32",
        ToI64 => "fcvt_i64",
        ToU64 => "fcvt_u64",
        /// From a signed integer: `a` is an `i32`.
        FromI32 => "fcvt_from_i32",
        /// From an unsigned integer: `a` is an `i32`.
        FromU32 => "fcvt_from_u32",
        /// `a` is an `i64`.
        FromI64 => "fcvt_from_i64",
        /// `a` is an `i64`.
        FromU64 => "fcvt_from_u64",
        /// From `fmt` to binary32.
        ToF32 => "fcvt_f32",
        /// From `fmt` to binary64.
        ToF64 => "fcvt_f64",
        /// The RISC-V `fclass` bit for `a` (one bit of 0-9 set).
        Class => "fclass",
    }
}

impl FloatOp {
    /// How many of `args` the operation reads.
    pub const fn arity(self) -> usize {
        match self {
            FloatOp::MulAdd | FloatOp::MulSub | FloatOp::NegMulSub | FloatOp::NegMulAdd => 3,
            FloatOp::Add
            | FloatOp::Sub
            | FloatOp::Mul
            | FloatOp::Div
            | FloatOp::Min
            | FloatOp::Max
            | FloatOp::Eq
            | FloatOp::Lt
            | FloatOp::Le => 2,
            _ => 1,
        }
    }

    /// The type of the operands, for format `fmt`.
    pub const fn operand_type(self, fmt: FloatFormat) -> Type {
        match self {
            FloatOp::FromI32 | FloatOp::FromU32 => Type::I32,
            FloatOp::FromI64 | FloatOp::FromU64 => Type::I64,
            _ => fmt.carrier(),
        }
    }
}

named_enum! {
    /// Ordering of an atomic access relative to other memory accesses.
    MemOrder {
        /// Atomic, but no ordering.
        Relaxed => "relaxed",
        /// Later accesses cannot be observed before this one.
        Acquire => "acquire",
        /// Earlier accesses are observed before this one.
        Release => "release",
        /// Both acquire and release.
        AcqRel => "acq_rel",
        /// Acquire and release, in a single total order with other
        /// sequentially consistent accesses.
        SeqCst => "seq_cst",
    }
}

named_enum! {
    /// Memory ordering fences, from weakest to strongest.
    FenceKind {
        /// Earlier loads are ordered before later loads and stores.
        Acquire => "acquire",
        /// Earlier loads and stores are ordered before later stores.
        Release => "release",
        /// Acquire and release together; earlier stores may still pass later
        /// loads (total store order, x86 and RISC-V `fence.tso`).
        AcqRel => "acq_rel",
        /// Every earlier access is ordered before every later one.
        SeqCst => "seq_cst",
    }
}

named_enum! {
    /// Guest exceptions raised by [`Op::TrapIf`] and [`Terminator::Trap`].
    #[non_exhaustive]
    TrapKind {
        /// The instruction could not be decoded or is not supported.
        IllegalInstruction => "illegal_instruction",
        /// The instruction could not be fetched: its address is unmapped or
        /// not executable.
        FetchFault => "fetch_fault",
        /// Integer division error (x86 `#DE`).
        DivideError => "divide_error",
        /// A memory access that must be aligned is not (RISC-V atomics).
        MisalignedAccess => "misaligned_access",
    }
}

named_enum! {
    /// Why a block hands control back to the runtime.
    #[non_exhaustive]
    ExitReason {
        /// System call (`ecall`, `syscall`, `svc`).
        Syscall => "syscall",
        /// Breakpoint (`ebreak`, `int3`, `brk`).
        Breakpoint => "breakpoint",
        /// Instruction memory may have changed (`fence.i`): translated code
        /// must be revalidated.
        SyncInstructionCache => "sync_icache",
    }
}

named_enum! {
    /// What kind of transfer a jump is, so backends can predict returns.
    JumpHint {
        /// An ordinary jump.
        None => "",
        /// A call: the return address was written by the block.
        Call => "call",
        /// A return from a call.
        Return => "return",
    }
}

/// How a block ends. Guest addresses are absolute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Terminator {
    /// Continue at a known guest address.
    Jump { target: u64, hint: JumpHint },
    /// Continue at `taken` if `cond` (a `Bool`) is true, else at `not_taken`.
    Branch {
        cond: Value,
        taken: u64,
        not_taken: u64,
    },
    /// Continue at a computed guest address (an `i64`).
    JumpIndirect { target: Value, hint: JumpHint },
    /// Return to the runtime for `reason`. `pc` is the address of the guest
    /// instruction that caused the exit, `next_pc` the one after it.
    Exit {
        reason: ExitReason,
        pc: u64,
        next_pc: u64,
    },
    /// Raise the guest exception `kind` at guest address `pc`.
    Trap { kind: TrapKind, pc: u64 },
}

impl Terminator {
    /// Calls `f` with every value the terminator reads.
    pub fn for_each_arg(&self, mut f: impl FnMut(Value)) {
        match *self {
            Terminator::Branch { cond, .. } => f(cond),
            Terminator::JumpIndirect { target, .. } => f(target),
            Terminator::Jump { .. } | Terminator::Exit { .. } | Terminator::Trap { .. } => {}
        }
    }
}
