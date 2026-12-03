//! The text format, for debugging, logs and tests.
//!
//! ```text
//! block 0x1000 {
//!   0x1000 (4):
//!     v0 = read_reg.i64 a0
//!     v1 = const.i64 0xffffffffffffffff
//!     v2 = add v0, v1
//!     write_reg a0, v2
//!   jump 0x1004
//! }
//! ```

use core::fmt;

use crate::{Block, JumpHint, MemFlags, Op, RegId, RegInfo, Stmt, Terminator, Type, Value};

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

struct Reg<'a>(&'a [RegInfo], RegId, u8);

impl fmt::Display for Reg<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Reg(regs, reg, offset) = *self;
        match regs.get(reg.0 as usize) {
            Some(info) => f.write_str(info.name)?,
            None => write!(f, "r{}", reg.0)?,
        }
        if offset != 0 {
            write!(f, "[{offset}]")?;
        }
        Ok(())
    }
}

impl fmt::Display for MemFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.endian.name())?;
        if self.align > 1 {
            write!(f, " align {}", self.align)?;
        }
        Ok(())
    }
}

fn hint(f: &mut fmt::Formatter<'_>, hint: JumpHint) -> fmt::Result {
    match hint {
        JumpHint::None => Ok(()),
        h => write!(f, " {}", h.name()),
    }
}

fn write_stmt(f: &mut fmt::Formatter<'_>, regs: &[RegInfo], stmt: &Stmt) -> fmt::Result {
    if let Some(v) = stmt.result {
        write!(f, "{v} = ")?;
    }
    let name = stmt.op.name();
    match stmt.op {
        Op::Const { ty, bits } => match ty {
            Type::Bool => write!(f, "{name}.{ty} {}", bits != 0),
            _ => write!(f, "{name}.{ty} {bits:#x}"),
        },
        Op::ReadReg { reg, offset, ty } => write!(f, "{name}.{ty} {}", Reg(regs, reg, offset)),
        Op::WriteReg { reg, offset, value } => {
            write!(f, "{name} {}, {value}", Reg(regs, reg, offset))
        }
        Op::Unary { arg, .. } => write!(f, "{name} {arg}"),
        Op::Binary { lhs, rhs, .. } => write!(f, "{name} {lhs}, {rhs}"),
        Op::Cmp { cond, lhs, rhs } => write!(f, "{name} {} {lhs}, {rhs}", cond.name()),
        Op::Select {
            cond,
            if_true,
            if_false,
        } => write!(f, "{name} {cond}, {if_true}, {if_false}"),
        Op::Convert { arg, to, .. } => write!(f, "{name}.{to} {arg}"),
        Op::Load { ty, addr, flags } => write!(f, "{name}.{ty} {addr} {flags}"),
        Op::Store { addr, value, flags } => write!(f, "{name} {addr}, {value} {flags}"),
        Op::Fence(kind) => write!(f, "{name} {}", kind.name()),
        Op::Float {
            op, fmt, args, rm, ..
        } => {
            write!(f, "{name}.{} ", fmt.name())?;
            for arg in &args[..op.arity()] {
                write!(f, "{arg}, ")?;
            }
            write!(f, "rm {rm}")
        }
        Op::AtomicRmw {
            op,
            ty,
            addr,
            value,
            flags,
            order,
        } => write!(
            f,
            "{name}.{}.{ty} {addr}, {value} {flags} {}",
            op.name(),
            order.name()
        ),
        Op::AtomicCas {
            ty,
            addr,
            expected,
            new,
            flags,
            order,
        } => write!(
            f,
            "{name}.{ty} {addr}, {expected}, {new} {flags} {}",
            order.name()
        ),
        Op::TrapIf { cond, kind } => write!(f, "{name} {cond}, {}", kind.name()),
    }
}

impl fmt::Display for Terminator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Terminator::Jump { target, hint: h } => {
                write!(f, "jump {target:#x}")?;
                hint(f, h)
            }
            Terminator::Branch {
                cond,
                taken,
                not_taken,
            } => write!(f, "branch {cond}, {taken:#x}, {not_taken:#x}"),
            Terminator::JumpIndirect { target, hint: h } => {
                write!(f, "jump_indirect {target}")?;
                hint(f, h)
            }
            Terminator::Exit {
                reason,
                pc,
                next_pc,
            } => write!(f, "exit {} pc={pc:#x} next={next_pc:#x}", reason.name()),
            Terminator::Trap { kind, pc } => write!(f, "trap {} pc={pc:#x}", kind.name()),
        }
    }
}

impl fmt::Display for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "block {:#x} {{", self.start)?;
        for inst in &self.insts {
            writeln!(f, "  {:#x} ({}):", inst.addr, inst.len)?;
            for stmt in &inst.stmts {
                f.write_str("    ")?;
                write_stmt(f, self.regs, stmt)?;
                f.write_str("\n")?;
            }
        }
        writeln!(f, "  {}", self.terminator)?;
        f.write_str("}")
    }
}
