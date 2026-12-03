//! Type checking and structural validation.

use core::fmt;

use crate::{Block, ConvertOp, Op, RegId, RegInfo, Stmt, Terminator, Type, UnaryOp, Value};

/// What is wrong with an operation or a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// A value is used before it is defined, or is not defined in the block.
    UndefinedValue(Value),
    /// An operand has the wrong type.
    WrongType {
        value: Value,
        found: Type,
        expected: &'static str,
    },
    /// The operation does not accept this type (`bswap.i8`, `load.bool`…).
    UnsupportedType { op: &'static str, ty: Type },
    /// A constant has bits set beyond its type's width.
    ConstOutOfRange { ty: Type, bits: u128 },
    /// A width conversion that does not widen (`zext`, `sext`) or narrow (`trunc`).
    InvalidConversion { op: ConvertOp, from: Type, to: Type },
    /// A register id outside the guest's register table.
    UnknownRegister(RegId),
    /// A register access past the end of the register.
    RegisterOutOfBounds { reg: RegId, offset: u8, ty: Type },
    /// A memory alignment that is not a power of two.
    InvalidAlignment(u8),
    /// A statement's result does not match its operation: missing, unexpected,
    /// not the next value number, or with a type other than the one recorded
    /// in [`Block::values`].
    BadResult,
    /// [`Block::values`] declares values that no statement defines.
    UnusedValueSlots,
    /// The first instruction is not at the block's start address, or an
    /// instruction has length 0.
    BadInstruction,
}

/// A validation error and where it was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValidateError {
    /// Address of the guest instruction, if the error is inside one.
    pub addr: Option<u64>,
    /// Index of the statement within that instruction, if any.
    pub stmt: Option<usize>,
    pub kind: ErrorKind,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            ErrorKind::UndefinedValue(v) => write!(f, "{v} is not defined"),
            ErrorKind::WrongType {
                value,
                found,
                expected,
            } => {
                write!(f, "{value} has type {found}, expected {expected}")
            }
            ErrorKind::UnsupportedType { op, ty } => write!(f, "{op} does not accept {ty}"),
            ErrorKind::ConstOutOfRange { ty, bits } => {
                write!(f, "constant {bits:#x} does not fit in {ty}")
            }
            ErrorKind::InvalidConversion { op, from, to } => {
                write!(f, "invalid conversion {} from {from} to {to}", op.name())
            }
            ErrorKind::UnknownRegister(reg) => write!(f, "unknown register r{}", reg.0),
            ErrorKind::RegisterOutOfBounds { reg, offset, ty } => {
                write!(
                    f,
                    "access of {ty} at offset {offset} is outside register r{}",
                    reg.0
                )
            }
            ErrorKind::InvalidAlignment(a) => write!(f, "alignment {a} is not a power of two"),
            ErrorKind::BadResult => f.write_str("statement result does not match its operation"),
            ErrorKind::UnusedValueSlots => f.write_str("value table has undefined entries"),
            ErrorKind::BadInstruction => f.write_str("bad guest instruction address or length"),
        }
    }
}

impl fmt::Display for ValidateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.addr, self.stmt) {
            (Some(addr), Some(i)) => write!(f, "at {addr:#x}, statement {i}: ")?,
            (Some(addr), None) => write!(f, "at {addr:#x}: ")?,
            _ => {}
        }
        write!(f, "{}", self.kind)
    }
}

impl core::error::Error for ValidateError {}

/// Type-checks `op` and returns the type of the value it defines, if any.
/// `ty` gives the type of already-defined values.
pub(crate) fn check_op(
    op: &Op,
    regs: &[RegInfo],
    ty: impl Fn(Value) -> Option<Type>,
) -> Result<Option<Type>, ErrorKind> {
    let get = |v: Value| ty(v).ok_or(ErrorKind::UndefinedValue(v));
    let int = |v: Value| match get(v)? {
        t if t.is_int() => Ok(t),
        found => Err(ErrorKind::WrongType {
            value: v,
            found,
            expected: "an integer",
        }),
    };
    let exact = |v: Value, want: Type, expected: &'static str| match get(v)? {
        t if t == want => Ok(t),
        found => Err(ErrorKind::WrongType {
            value: v,
            found,
            expected,
        }),
    };
    let reg = |r: RegId, offset: u8, t: Type| {
        let info = regs
            .get(r.0 as usize)
            .ok_or(ErrorKind::UnknownRegister(r))?;
        let size = t.bytes().ok_or(ErrorKind::UnsupportedType {
            op: "register access",
            ty: t,
        })?;
        if u16::from(offset) + u16::from(size) > u16::from(info.size) {
            return Err(ErrorKind::RegisterOutOfBounds {
                reg: r,
                offset,
                ty: t,
            });
        }
        Ok(())
    };
    let flags = |align: u8| {
        if align.is_power_of_two() {
            Ok(())
        } else {
            Err(ErrorKind::InvalidAlignment(align))
        }
    };

    let result = match *op {
        Op::Const { ty, bits } => {
            if bits & !ty.mask() != 0 {
                return Err(ErrorKind::ConstOutOfRange { ty, bits });
            }
            Some(ty)
        }
        Op::ReadReg {
            reg: r,
            offset,
            ty: t,
        } => {
            reg(r, offset, t)?;
            Some(t)
        }
        Op::WriteReg {
            reg: r,
            offset,
            value,
        } => {
            reg(r, offset, get(value)?)?;
            None
        }
        Op::Unary { op, arg } => {
            let t = get(arg)?;
            let ok = match op {
                UnaryOp::Not => true,
                UnaryOp::Bswap => t.is_int() && t != Type::I8,
                UnaryOp::Neg | UnaryOp::Clz | UnaryOp::Ctz | UnaryOp::Popcnt => t.is_int(),
            };
            if !ok {
                return Err(ErrorKind::UnsupportedType {
                    op: op.name(),
                    ty: t,
                });
            }
            Some(t)
        }
        Op::Binary { op, lhs, rhs } => {
            let t = get(lhs)?;
            if !t.is_int() && !(t == Type::Bool && op.accepts_bool()) {
                return Err(ErrorKind::UnsupportedType {
                    op: op.name(),
                    ty: t,
                });
            }
            if op.is_shift() {
                int(rhs)?;
            } else {
                exact(rhs, t, "the type of the left operand")?;
            }
            Some(t)
        }
        Op::Cmp { lhs, rhs, .. } => {
            let t = int(lhs)?;
            exact(rhs, t, "the type of the left operand")?;
            Some(Type::Bool)
        }
        Op::Select {
            cond,
            if_true,
            if_false,
        } => {
            exact(cond, Type::Bool, "bool")?;
            let t = get(if_true)?;
            exact(if_false, t, "the type of the true operand")?;
            Some(t)
        }
        Op::Convert { op, arg, to } => {
            let from = get(arg)?;
            let ok = match op {
                ConvertOp::Zext => to.is_int() && from.bits() < to.bits(),
                ConvertOp::Sext => from.is_int() && to.is_int() && from.bits() < to.bits(),
                ConvertOp::Trunc => from.is_int() && to.is_int() && from.bits() > to.bits(),
            };
            if !ok {
                return Err(ErrorKind::InvalidConversion { op, from, to });
            }
            Some(to)
        }
        Op::Load {
            ty: t,
            addr,
            flags: f,
        } => {
            exact(addr, Type::I64, "i64")?;
            flags(f.align)?;
            if !t.is_int() {
                return Err(ErrorKind::UnsupportedType { op: "load", ty: t });
            }
            Some(t)
        }
        Op::Store {
            addr,
            value,
            flags: f,
        } => {
            exact(addr, Type::I64, "i64")?;
            flags(f.align)?;
            int(value)?;
            None
        }
        Op::Fence(_) => None,
        Op::Float {
            op, fmt, args, rm, ..
        } => {
            let want = op.operand_type(fmt);
            for &arg in &args[..op.arity()] {
                exact(arg, want, "the operation's operand type")?;
            }
            exact(rm, Type::I8, "i8")?;
            Some(Type::I128)
        }
        Op::AtomicRmw {
            ty: t,
            addr,
            value,
            flags: f,
            ..
        } => {
            exact(addr, Type::I64, "i64")?;
            flags(f.align)?;
            if !t.is_int() {
                return Err(ErrorKind::UnsupportedType {
                    op: "atomic_rmw",
                    ty: t,
                });
            }
            exact(value, t, "the access type")?;
            Some(t)
        }
        Op::AtomicCas {
            ty: t,
            addr,
            expected,
            new,
            flags: f,
            ..
        } => {
            exact(addr, Type::I64, "i64")?;
            flags(f.align)?;
            if !t.is_int() {
                return Err(ErrorKind::UnsupportedType {
                    op: "atomic_cas",
                    ty: t,
                });
            }
            exact(expected, t, "the access type")?;
            exact(new, t, "the access type")?;
            Some(t)
        }
        Op::TrapIf { cond, .. } => {
            exact(cond, Type::Bool, "bool")?;
            None
        }
    };
    Ok(result)
}

/// Type-checks a terminator's operands.
pub(crate) fn check_terminator(
    term: &Terminator,
    ty: impl Fn(Value) -> Option<Type>,
) -> Result<(), ErrorKind> {
    let (value, want, expected) = match *term {
        Terminator::Branch { cond, .. } => (cond, Type::Bool, "bool"),
        Terminator::JumpIndirect { target, .. } => (target, Type::I64, "i64"),
        _ => return Ok(()),
    };
    match ty(value) {
        None => Err(ErrorKind::UndefinedValue(value)),
        Some(t) if t == want => Ok(()),
        Some(found) => Err(ErrorKind::WrongType {
            value,
            found,
            expected,
        }),
    }
}

impl Block {
    /// Checks that the block is well formed: every value is defined once,
    /// before use, with the type recorded in [`Block::values`]; every
    /// operation is well typed; registers exist and accesses stay inside them;
    /// the first instruction is at [`Block::start`].
    ///
    /// Blocks made with [`BlockBuilder`](crate::BlockBuilder) are always valid;
    /// this is for blocks changed by optimization passes or built by hand.
    pub fn validate(&self) -> Result<(), ValidateError> {
        let mut defined = 0usize;
        let ty =
            |defined: usize| move |v: Value| (v.index() < defined).then(|| self.values[v.index()]);

        if let Some(first) = self.insts.first()
            && first.addr != self.start
        {
            return Err(ValidateError {
                addr: Some(first.addr),
                stmt: None,
                kind: ErrorKind::BadInstruction,
            });
        }

        for inst in &self.insts {
            let at = |stmt: Option<usize>, kind| ValidateError {
                addr: Some(inst.addr),
                stmt,
                kind,
            };
            if inst.len == 0 {
                return Err(at(None, ErrorKind::BadInstruction));
            }
            for (i, Stmt { result, op }) in inst.stmts.iter().enumerate() {
                let result_ty = check_op(op, self.regs, ty(defined)).map_err(|k| at(Some(i), k))?;
                match (result, result_ty) {
                    (None, None) => {}
                    (Some(v), Some(t))
                        if v.index() == defined && self.values.get(defined) == Some(&t) =>
                    {
                        defined += 1;
                    }
                    _ => return Err(at(Some(i), ErrorKind::BadResult)),
                }
            }
        }

        if defined != self.values.len() {
            return Err(ValidateError {
                addr: None,
                stmt: None,
                kind: ErrorKind::UnusedValueSlots,
            });
        }
        check_terminator(&self.terminator, ty(defined)).map_err(|kind| ValidateError {
            addr: None,
            stmt: None,
            kind,
        })
    }
}
