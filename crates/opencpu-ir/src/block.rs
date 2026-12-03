//! Blocks, statements and the guest register file.

use alloc::vec::Vec;

use crate::{Op, Terminator, Type};

/// Identifies a guest register: an index into the guest's [`RegInfo`] table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegId(pub u16);

/// Describes one guest register. Each guest architecture provides a static
/// table of these; [`RegId`] indexes it.
///
/// The program counter is not a register in the IR: guest addresses are
/// constants known at translation time, and terminators give the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RegInfo {
    /// Name in the text format (`a0`, `rax`…).
    pub name: &'static str,
    /// Size in bytes.
    pub size: u8,
}

/// A value defined in a block, numbered from 0 in order of definition.
///
/// Values are local to their block and defined exactly once (SSA within the
/// block). Nothing flows between blocks except through guest registers and
/// memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Value(pub u32);

impl Value {
    /// The value's number, usable as an index into [`Block::values`].
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// An operation and, if it produces one, the value it defines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stmt {
    pub result: Option<Value>,
    pub op: Op,
}

/// The IR of one guest instruction.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GuestInst {
    /// Guest address of the instruction.
    pub addr: u64,
    /// Length of the instruction in bytes.
    pub len: u8,
    /// Its operations, in execution order.
    pub stmts: Vec<Stmt>,
}

/// A translation block: a straight-line sequence of guest instructions with a
/// single entry at `start` and a single [`Terminator`].
///
/// Keeping the operations grouped by guest instruction gives backends what
/// they need for precise exceptions: when an operation faults, the guest
/// state must reflect every earlier [`GuestInst`] and none of the faulting one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Block {
    /// Guest address of the first instruction.
    pub start: u64,
    /// The guest's register table, which [`RegId`]s index.
    pub regs: &'static [RegInfo],
    /// The type of each value, indexed by [`Value::index`].
    pub values: Vec<Type>,
    /// The guest instructions, in order.
    pub insts: Vec<GuestInst>,
    /// How the block ends.
    pub terminator: Terminator,
}

impl Block {
    /// The type of `value`.
    ///
    /// # Panics
    ///
    /// If `value` is not defined in this block.
    pub fn value_type(&self, value: Value) -> Type {
        self.values[value.index()]
    }

    /// Every statement of the block, in execution order.
    pub fn stmts(&self) -> impl Iterator<Item = &Stmt> {
        self.insts.iter().flat_map(|inst| &inst.stmts)
    }
}
