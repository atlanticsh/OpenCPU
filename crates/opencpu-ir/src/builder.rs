//! Building blocks one guest instruction at a time.

use alloc::vec::Vec;

use crate::validate::{check_op, check_terminator};
use crate::{
    AtomicRmwOp, BinaryOp, Block, ConvertOp, FenceKind, FloatFormat, FloatOp, GuestInst, IntCC,
    MemFlags, MemOrder, Op, RegId, RegInfo, Stmt, Terminator, TrapKind, Type, UnaryOp, Value,
};

/// Builds a [`Block`], type-checking every operation as it is added.
///
/// A type error here is a bug in the lifter, so the builder panics with a
/// description instead of returning an error.
///
/// ```
/// use opencpu_ir::{BinaryOp, BlockBuilder, JumpHint, RegId, RegInfo, Terminator, Type};
///
/// static REGS: [RegInfo; 2] = [RegInfo { name: "a0", size: 8 }, RegInfo { name: "a1", size: 8 }];
/// const A0: RegId = RegId(0);
/// const A1: RegId = RegId(1);
///
/// // add a0, a0, a1
/// let mut b = BlockBuilder::new(&REGS, 0x1000);
/// b.begin_inst(0x1000, 4);
/// let x = b.read_reg(A0, Type::I64);
/// let y = b.read_reg(A1, Type::I64);
/// let sum = b.binary(BinaryOp::Add, x, y);
/// b.write_reg(A0, sum);
/// let block = b.finish(Terminator::Jump { target: 0x1004, hint: JumpHint::None });
///
/// assert!(block.validate().is_ok());
/// ```
#[derive(Debug)]
pub struct BlockBuilder {
    start: u64,
    regs: &'static [RegInfo],
    values: Vec<Type>,
    insts: Vec<GuestInst>,
}

impl BlockBuilder {
    /// Starts a block at guest address `start` for a guest with register table `regs`.
    pub fn new(regs: &'static [RegInfo], start: u64) -> BlockBuilder {
        BlockBuilder {
            start,
            regs,
            values: Vec::new(),
            insts: Vec::new(),
        }
    }

    /// Starts the IR of the guest instruction at `addr`, `len` bytes long.
    /// Following operations belong to it.
    ///
    /// # Panics
    ///
    /// If `len` is 0, or if this is the first instruction and `addr` is not
    /// the block's start.
    pub fn begin_inst(&mut self, addr: u64, len: u8) {
        assert!(len > 0, "guest instruction at {addr:#x} has length 0");
        assert!(
            !self.insts.is_empty() || addr == self.start,
            "first instruction at {addr:#x}, but the block starts at {:#x}",
            self.start
        );
        self.insts.push(GuestInst {
            addr,
            len,
            stmts: Vec::new(),
        });
    }

    /// The type of a value defined so far.
    ///
    /// # Panics
    ///
    /// If `value` is not defined yet.
    pub fn value_type(&self, value: Value) -> Type {
        self.values[value.index()]
    }

    /// `true` if no guest instruction has been started.
    pub fn is_empty(&self) -> bool {
        self.insts.is_empty()
    }

    /// Adds `op` to the current guest instruction and returns the value it
    /// defines, if any.
    ///
    /// # Panics
    ///
    /// If no instruction was started with [`begin_inst`](Self::begin_inst), or
    /// if `op` is ill-typed.
    pub fn push(&mut self, op: Op) -> Option<Value> {
        let values = &self.values;
        let result_ty = match check_op(&op, self.regs, |v| values.get(v.index()).copied()) {
            Ok(t) => t,
            Err(e) => panic!("invalid IR operation {op:?}: {e}"),
        };
        let result = result_ty.map(|t| {
            let v = Value(u32::try_from(self.values.len()).expect("too many values in a block"));
            self.values.push(t);
            v
        });
        let inst = self
            .insts
            .last_mut()
            .expect("begin_inst must be called before adding operations");
        inst.stmts.push(Stmt { result, op });
        result
    }

    fn push_value(&mut self, op: Op) -> Value {
        self.push(op).expect("operation defines a value")
    }

    /// An integer constant. `value` is truncated to the type's width, so
    /// negative numbers give their two's complement (`iconst(I32, -1)` is
    /// `0xffff_ffff`).
    pub fn iconst(&mut self, ty: Type, value: i64) -> Value {
        assert!(ty.is_int(), "iconst of {ty}");
        let bits = (i128::from(value) as u128) & ty.mask();
        self.push_value(Op::Const { ty, bits })
    }

    /// A `Bool` constant.
    pub fn bool_const(&mut self, value: bool) -> Value {
        self.push_value(Op::Const {
            ty: Type::Bool,
            bits: u128::from(value),
        })
    }

    /// Reads a whole register as `ty` (offset 0).
    pub fn read_reg(&mut self, reg: RegId, ty: Type) -> Value {
        self.read_reg_at(reg, 0, ty)
    }

    /// Reads `ty` bytes of a register starting at byte `offset`.
    pub fn read_reg_at(&mut self, reg: RegId, offset: u8, ty: Type) -> Value {
        self.push_value(Op::ReadReg { reg, offset, ty })
    }

    /// Writes `value` at the start of a register (offset 0), leaving any
    /// bytes beyond its width unchanged.
    pub fn write_reg(&mut self, reg: RegId, value: Value) {
        self.write_reg_at(reg, 0, value);
    }

    /// Writes `value` into a register at byte `offset`.
    pub fn write_reg_at(&mut self, reg: RegId, offset: u8, value: Value) {
        self.push(Op::WriteReg { reg, offset, value });
    }

    pub fn unary(&mut self, op: UnaryOp, arg: Value) -> Value {
        self.push_value(Op::Unary { op, arg })
    }

    pub fn binary(&mut self, op: BinaryOp, lhs: Value, rhs: Value) -> Value {
        self.push_value(Op::Binary { op, lhs, rhs })
    }

    pub fn cmp(&mut self, cond: IntCC, lhs: Value, rhs: Value) -> Value {
        self.push_value(Op::Cmp { cond, lhs, rhs })
    }

    pub fn select(&mut self, cond: Value, if_true: Value, if_false: Value) -> Value {
        self.push_value(Op::Select {
            cond,
            if_true,
            if_false,
        })
    }

    pub fn convert(&mut self, op: ConvertOp, arg: Value, to: Type) -> Value {
        self.push_value(Op::Convert { op, arg, to })
    }

    pub fn zext(&mut self, arg: Value, to: Type) -> Value {
        self.convert(ConvertOp::Zext, arg, to)
    }

    pub fn sext(&mut self, arg: Value, to: Type) -> Value {
        self.convert(ConvertOp::Sext, arg, to)
    }

    pub fn trunc(&mut self, arg: Value, to: Type) -> Value {
        self.convert(ConvertOp::Trunc, arg, to)
    }

    pub fn load(&mut self, ty: Type, addr: Value, flags: MemFlags) -> Value {
        self.push_value(Op::Load { ty, addr, flags })
    }

    pub fn store(&mut self, addr: Value, value: Value, flags: MemFlags) {
        self.push(Op::Store { addr, value, flags });
    }

    pub fn fence(&mut self, kind: FenceKind) {
        self.push(Op::Fence(kind));
    }

    /// A floating-point operation; unused `args` slots may repeat any value.
    pub fn float(&mut self, op: FloatOp, fmt: FloatFormat, args: [Value; 3], rm: Value) -> Value {
        self.push_value(Op::Float { op, fmt, args, rm })
    }

    pub fn atomic_rmw(
        &mut self,
        op: AtomicRmwOp,
        ty: Type,
        addr: Value,
        value: Value,
        flags: MemFlags,
        order: MemOrder,
    ) -> Value {
        self.push_value(Op::AtomicRmw {
            op,
            ty,
            addr,
            value,
            flags,
            order,
        })
    }

    pub fn atomic_cas(
        &mut self,
        ty: Type,
        addr: Value,
        expected: Value,
        new: Value,
        flags: MemFlags,
        order: MemOrder,
    ) -> Value {
        self.push_value(Op::AtomicCas {
            ty,
            addr,
            expected,
            new,
            flags,
            order,
        })
    }

    pub fn trap_if(&mut self, cond: Value, kind: TrapKind) {
        self.push(Op::TrapIf { cond, kind });
    }

    /// Ends the block with `terminator`.
    ///
    /// # Panics
    ///
    /// If the terminator's operands are ill-typed.
    pub fn finish(self, terminator: Terminator) -> Block {
        let values = &self.values;
        if let Err(e) = check_terminator(&terminator, |v| values.get(v.index()).copied()) {
            panic!("invalid terminator {terminator:?}: {e}");
        }
        Block {
            start: self.start,
            regs: self.regs,
            values: self.values,
            insts: self.insts,
            terminator,
        }
    }
}
