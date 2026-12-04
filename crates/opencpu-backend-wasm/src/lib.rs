//! OpenCPU backend that compiles IR blocks to WebAssembly.
//!
//! [`compile`] turns a batch of [`Block`]s into one Wasm module with one
//! function per block. The runtime instantiates it with a few imports and
//! calls a block's function to run guest code until something needs the
//! runtime: a system call, a fault, a block that is not compiled, or the end
//! of the time slice. Between compiled blocks control never leaves Wasm:
//! each block ends with a tail call (`return_call_indirect`) to the next.
//!
//! # The ABI
//!
//! The module imports, from `env`:
//!
//! - `state`, a memory holding the guest registers at [`REGS`] (laid out as
//!   the interpreter's `RegFile`: every register in table order, 8 bytes
//!   each), the exit record ([`EXIT_PC`], [`EXIT_NEXT`], [`EXIT_ADDR`],
//!   [`EXIT_INFO`]), the slice budget ([`BUDGET`]) and the instruction
//!   counter ([`INSTS`]), and one lookup table per process (a context: the
//!   `ctx` argument of every block function).
//! - `table`, the `funcref` table holding every compiled block; this
//!   module's functions go at the slots [`compile`] is given.
//! - Functions for what Wasm cannot do with the same meaning as the
//!   interpreter: guest memory accesses (`load`, `faulted`, `store`) and
//!   floating point (`float`, `float_flags`). Their signatures are
//!   documented on [`Helper`].
//!
//! A block function has the type `(ctx: i32) -> i32`. It returns an
//! [`ExitCode`] with details in the exit record. The context is a hash table
//! of [`LOOKUP_ENTRIES`] entries of 16 bytes (`pc: u64`, `slot: u32`,
//! padding) mapping guest addresses to compiled blocks, direct-mapped by
//! [`lookup_index`]. The runtime fills it; a block whose next address is
//! not there returns [`ExitCode::Lookup`].
//!
//! # Precise state
//!
//! Registers live in Wasm locals while a block runs and are written back
//! when it leaves. An instruction whose operations can fault keeps its
//! register writes aside until it completes, so a fault leaves the
//! registers exactly as the interpreter would: every earlier instruction
//! done, none of the faulting one.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod encode;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use encode::*;
use opencpu_ir::{
    AtomicRmwOp, BinaryOp, Block, ConvertOp, Endian, ExitReason, FloatFormat, FloatOp, IntCC, Op,
    Stmt, Terminator, TrapKind, Type, UnaryOp, Value,
};

/// Offset of the guest registers in the state memory.
pub const REGS: u32 = 0;
/// Exit record: the address to continue at (`Lookup`), or of the
/// instruction that exited, trapped or faulted (`u64`).
pub const EXIT_PC: u32 = 1024;
/// Exit record: the address after an exiting instruction (`u64`).
pub const EXIT_NEXT: u32 = 1032;
/// Exit record: the faulting data address (`u64`).
pub const EXIT_ADDR: u32 = 1040;
/// Exit record: the exit reason or trap kind index, or for a fault 1 if
/// it was a write (`u32`).
pub const EXIT_INFO: u32 = 1048;
/// Blocks left in the time slice (`i64`): each block takes one, and a jump
/// to the next block exits instead when none are left.
pub const BUDGET: u32 = 1056;
/// Guest instructions run (`u64`), added to by each block.
pub const INSTS: u32 = 1064;
/// Where contexts can start in the state memory.
pub const STATE_SIZE: u32 = 4096;
/// Entries in a context's lookup table.
pub const LOOKUP_ENTRIES: u32 = 16384;
/// Bytes of one context.
pub const CTX_SIZE: u32 = LOOKUP_ENTRIES * 16;
/// What `load` returns when the access faulted; the block then asks
/// `faulted` to tell a fault from a load of this very value.
pub const LOAD_FAULT: i64 = 0x7ff0_dead_beef_0bad;

/// The entry of the lookup table for guest address `pc`.
pub const fn lookup_index(pc: u64) -> u32 {
    (((pc >> 1) ^ (pc >> 15)) & (LOOKUP_ENTRIES as u64 - 1)) as u32
}

/// Why a block function returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ExitCode {
    /// Continue at [`EXIT_PC`], which the lookup table did not have (or the
    /// slice is over).
    Lookup = 0,
    /// The instruction at [`EXIT_PC`] needs the runtime
    /// ([`exit_reason`]`(`[`EXIT_INFO`]`)`); continue at [`EXIT_NEXT`].
    Exit = 1,
    /// The instruction at [`EXIT_PC`] raised [`trap_kind`]`(`[`EXIT_INFO`]`)`.
    Trap = 2,
    /// The instruction at [`EXIT_PC`] faulted accessing [`EXIT_ADDR`].
    Fault = 3,
}

impl ExitCode {
    pub fn from_u32(n: u32) -> Option<ExitCode> {
        Some(match n {
            0 => ExitCode::Lookup,
            1 => ExitCode::Exit,
            2 => ExitCode::Trap,
            3 => ExitCode::Fault,
            _ => return None,
        })
    }
}

/// The helper functions a module imports, in import order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Helper {
    /// `load(addr: i64, size: i32) -> i64`: the `size` bytes at `addr`,
    /// little-endian and zero-extended, or [`LOAD_FAULT`] if the access
    /// faulted.
    Load,
    /// `faulted() -> i32`: 1 if the last `load` faulted.
    Faulted,
    /// `store(addr: i64, size: i32, value: i64) -> i32`: stores the low
    /// `size` bytes of `value`; 1 if it faulted (nothing is stored).
    Store,
    /// `float(op: i32, fmt: i32, a: i64, b: i64, c: i64, rm: i32) -> i64`:
    /// [`Op::Float`]'s value ([`float_op`], [`float_format`]); unused
    /// operands are 0.
    Float,
    /// `float_flags() -> i32`: the exception flags of the last `float`.
    FloatFlags,
}

impl Helper {
    pub const ALL: [Helper; 5] = [
        Helper::Load,
        Helper::Faulted,
        Helper::Store,
        Helper::Float,
        Helper::FloatFlags,
    ];

    /// The import's name.
    pub const fn name(self) -> &'static str {
        match self {
            Helper::Load => "load",
            Helper::Faulted => "faulted",
            Helper::Store => "store",
            Helper::Float => "float",
            Helper::FloatFlags => "float_flags",
        }
    }
}

const EXIT_REASONS: [ExitReason; 3] = [
    ExitReason::Syscall,
    ExitReason::Breakpoint,
    ExitReason::SyncInstructionCache,
];
const TRAP_KINDS: [TrapKind; 4] = [
    TrapKind::IllegalInstruction,
    TrapKind::FetchFault,
    TrapKind::DivideError,
    TrapKind::MisalignedAccess,
];
const FLOAT_OPS: [FloatOp; 25] = [
    FloatOp::Add,
    FloatOp::Sub,
    FloatOp::Mul,
    FloatOp::Div,
    FloatOp::Sqrt,
    FloatOp::MulAdd,
    FloatOp::MulSub,
    FloatOp::NegMulSub,
    FloatOp::NegMulAdd,
    FloatOp::Min,
    FloatOp::Max,
    FloatOp::Eq,
    FloatOp::Lt,
    FloatOp::Le,
    FloatOp::ToI32,
    FloatOp::ToU32,
    FloatOp::ToI64,
    FloatOp::ToU64,
    FloatOp::FromI32,
    FloatOp::FromU32,
    FloatOp::FromI64,
    FloatOp::FromU64,
    FloatOp::ToF32,
    FloatOp::ToF64,
    FloatOp::Class,
];

/// The exit reason of an [`EXIT_INFO`] number.
pub fn exit_reason(n: u32) -> Option<ExitReason> {
    EXIT_REASONS.get(n as usize).copied()
}

/// The trap kind of an [`EXIT_INFO`] number.
pub fn trap_kind(n: u32) -> Option<TrapKind> {
    TRAP_KINDS.get(n as usize).copied()
}

/// The float operation of a `float` helper's `op` argument.
pub fn float_op(n: u32) -> Option<FloatOp> {
    FLOAT_OPS.get(n as usize).copied()
}

/// The float format of a `float` helper's `fmt` argument.
pub fn float_format(n: u32) -> Option<FloatFormat> {
    match n {
        0 => Some(FloatFormat::F32),
        1 => Some(FloatFormat::F64),
        _ => None,
    }
}

fn index_of<T: PartialEq>(list: &[T], x: &T) -> Option<u32> {
    list.iter().position(|y| y == x).map(|i| i as u32)
}

/// Whether [`compile`] can compile `block`. Blocks it cannot (big-endian
/// accesses, wide registers, 128-bit arithmetic other than reading a
/// `float` result) stay with the interpreter.
pub fn supported(block: &Block) -> bool {
    if block.regs.iter().any(|r| r.size != 8) {
        return false;
    }
    let consts = constants(block);
    let ty = |v: Value| block.value_type(v);
    let narrow = |t: Type| t != Type::I128;
    for stmt in block.stmts() {
        let ok = match stmt.op {
            Op::Const { .. } | Op::Fence(_) => true,
            Op::ReadReg { offset, ty: t, .. } => {
                narrow(t) && t != Type::Bool && offset as u32 + t.bits() / 8 <= 8
            }
            Op::WriteReg { offset, value, .. } => {
                let t = ty(value);
                narrow(t) && t != Type::Bool && offset as u32 + t.bits() / 8 <= 8
            }
            Op::Unary { arg, .. } => narrow(ty(arg)),
            Op::Binary { op, lhs, rhs } => {
                narrow(ty(lhs)) && narrow(ty(rhs))
                    || (op == BinaryOp::UShr
                        && ty(lhs) == Type::I128
                        && consts[rhs.index()].is_some())
            }
            Op::Cmp { lhs, .. } => narrow(ty(lhs)),
            Op::Select { if_true, .. } => narrow(ty(if_true)),
            Op::Convert { arg, to, .. } => narrow(to) || narrow(ty(arg)),
            Op::Load { ty: t, flags, .. } => {
                narrow(t) && t != Type::Bool && flags.endian == Endian::Little
            }
            Op::Store { value, flags, .. } => {
                narrow(ty(value)) && ty(value) != Type::Bool && flags.endian == Endian::Little
            }
            Op::AtomicRmw { ty: t, flags, .. } | Op::AtomicCas { ty: t, flags, .. } => {
                narrow(t) && t != Type::Bool && flags.endian == Endian::Little
            }
            Op::Float { op, .. } => index_of(&FLOAT_OPS, &op).is_some(),
            Op::TrapIf { kind, .. } => index_of(&TRAP_KINDS, &kind).is_some(),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    match block.terminator {
        Terminator::Jump { .. } | Terminator::Branch { .. } | Terminator::JumpIndirect { .. } => {
            true
        }
        Terminator::Exit { reason, .. } => index_of(&EXIT_REASONS, &reason).is_some(),
        Terminator::Trap { kind, .. } => index_of(&TRAP_KINDS, &kind).is_some(),
        _ => false,
    }
}

/// The constant each value is, if it is defined by `Op::Const`.
fn constants(block: &Block) -> Vec<Option<u128>> {
    let mut c = vec![None; block.values.len()];
    for stmt in block.stmts() {
        if let (Some(r), Op::Const { bits, .. }) = (stmt.result, stmt.op) {
            c[r.index()] = Some(bits);
        }
    }
    c
}

/// Compiles `blocks` (each [`supported`]) into a module whose functions go
/// to table slots `first_slot`, `first_slot + 1`… in order.
pub fn compile(blocks: &[&Block], first_slot: u32) -> Vec<u8> {
    let mut m = Module::default();
    let block_ty = m.ty(&[ValType::I32], &[ValType::I32]);
    let helper_types = [
        m.ty(&[ValType::I64, ValType::I32], &[ValType::I64]),
        m.ty(&[], &[ValType::I32]),
        m.ty(&[ValType::I64, ValType::I32, ValType::I64], &[ValType::I32]),
        m.ty(
            &[
                ValType::I32,
                ValType::I32,
                ValType::I64,
                ValType::I64,
                ValType::I64,
                ValType::I32,
            ],
            &[ValType::I64],
        ),
        m.ty(&[], &[ValType::I32]),
    ];
    m.imports.push(Import::Memory {
        name: "state",
        min_pages: 1,
    });
    m.imports.push(Import::Table {
        name: "table",
        min: first_slot + blocks.len() as u32,
    });
    for (h, ty) in Helper::ALL.iter().zip(helper_types) {
        m.imports.push(Import::Func { name: h.name(), ty });
    }
    let helpers = Helper::ALL.len() as u32;
    for block in blocks {
        m.funcs.push(block_ty);
        m.bodies.push(Lower::new(block, block_ty).body());
    }
    m.elements = Some((
        first_slot,
        (0..blocks.len() as u32).map(|i| helpers + i).collect(),
    ));
    m.finish()
}

/// Wasm locals for an IR value: one, or two (low and high halves) for an
/// `i128`.
#[derive(Clone, Copy)]
enum Slot {
    One(u32),
    Wide(u32, u32),
}

/// Lowers one block to a function body.
struct Lower<'a> {
    block: &'a Block,
    block_ty: u32,
    code: Code,
    /// Types of locals after the parameter.
    locals: Vec<ValType>,
    values: Vec<Option<Slot>>,
    consts: Vec<Option<u128>>,
    /// Register number to (offset in the register file, local).
    regs: BTreeMap<u16, (u32, u32)>,
    /// Registers written by finished instructions.
    dirty: Vec<u16>,
    /// The current instruction's writes kept aside: register to local.
    pending: BTreeMap<u16, u32>,
}

const CTX: u32 = 0;

fn class(ty: Type) -> ValType {
    if ty == Type::I64 {
        ValType::I64
    } else {
        ValType::I32
    }
}

/// The mask of a narrow `i32`-class type, or `None` for `i32` itself.
fn mask32(ty: Type) -> Option<i32> {
    match ty {
        Type::Bool => Some(1),
        Type::I8 => Some(0xff),
        Type::I16 => Some(0xffff),
        _ => None,
    }
}

fn may_fault(op: &Op) -> bool {
    matches!(
        op,
        Op::Load { .. }
            | Op::Store { .. }
            | Op::AtomicRmw { .. }
            | Op::AtomicCas { .. }
            | Op::TrapIf { .. }
    )
}

impl<'a> Lower<'a> {
    fn new(block: &'a Block, block_ty: u32) -> Lower<'a> {
        Lower {
            block,
            block_ty,
            code: Code::new(),
            locals: Vec::new(),
            values: vec![None; block.values.len()],
            consts: constants(block),
            regs: BTreeMap::new(),
            dirty: Vec::new(),
            pending: BTreeMap::new(),
        }
    }

    fn local(&mut self, ty: ValType) -> u32 {
        self.locals.push(ty);
        self.locals.len() as u32 // the parameter is local 0
    }

    fn ty(&self, v: Value) -> Type {
        self.block.value_type(v)
    }

    /// The local of a narrow value.
    fn one(&self, v: Value) -> u32 {
        match self.values[v.index()] {
            Some(Slot::One(l)) => l,
            _ => unreachable!("value {v:?} is not a defined narrow value"),
        }
    }

    fn wide(&self, v: Value) -> (u32, u32) {
        match self.values[v.index()] {
            Some(Slot::Wide(lo, hi)) => (lo, hi),
            _ => unreachable!("value {v:?} is not a defined wide value"),
        }
    }

    fn get(&mut self, v: Value) -> &mut Self {
        let l = self.one(v);
        self.code.local_get(l);
        self
    }

    /// Defines `r` from the value on the stack.
    fn define(&mut self, r: Value) {
        let l = self.local(class(self.ty(r)));
        self.values[r.index()] = Some(Slot::One(l));
        self.code.local_set(l);
    }

    /// Masks the `i32` on the stack to `ty`'s width.
    fn wrap(&mut self, ty: Type) {
        if let Some(m) = mask32(ty) {
            self.code.i32_const(m).op(I32_AND);
        }
    }

    /// Pushes `v` widened to an `i64` (zero-extended).
    fn get64(&mut self, v: Value) {
        self.get(v);
        if class(self.ty(v)) == ValType::I32 {
            self.code.op(I64_EXTEND_I32_U);
        }
    }

    fn body(mut self) -> Vec<u8> {
        let block = self.block;
        // Register offsets: every register is 8 bytes (checked by
        // `supported`).
        let mut used: Vec<u16> = Vec::new();
        for stmt in block.stmts() {
            match stmt.op {
                Op::ReadReg { reg, .. } | Op::WriteReg { reg, .. } => used.push(reg.0),
                _ => {}
            }
        }
        used.sort_unstable();
        used.dedup();
        for &r in &used {
            let l = self.local(ValType::I64);
            let off = REGS + u32::from(r) * 8;
            self.regs.insert(r, (off, l));
            self.code.i32_const(0).mem(I64_LOAD, 3, off).local_set(l);
        }
        // This block takes one from the budget and counts its
        // instructions.
        self.code
            .i32_const(0)
            .i32_const(0)
            .mem(I64_LOAD, 3, BUDGET)
            .i64_const(1)
            .op(I64_SUB)
            .mem(I64_STORE, 3, BUDGET);
        self.code
            .i32_const(0)
            .i32_const(0)
            .mem(I64_LOAD, 3, INSTS)
            .i64_const(block.insts.len() as i64)
            .op(I64_ADD)
            .mem(I64_STORE, 3, INSTS);

        for inst in &block.insts {
            let faults = inst.stmts.iter().any(|s| may_fault(&s.op));
            for stmt in &inst.stmts {
                self.stmt(stmt, inst.addr, faults);
            }
            // Commit the instruction's writes.
            let pending = core::mem::take(&mut self.pending);
            for (r, tmp) in pending {
                let (_, l) = self.regs[&r];
                self.code.local_get(tmp).local_set(l);
                self.dirty.push(r);
            }
        }
        self.terminator();

        let mut body = Vec::new();
        // Locals, in runs of one type.
        let mut runs: Vec<(u32, ValType)> = Vec::new();
        for &t in &self.locals {
            match runs.last_mut() {
                Some((n, last)) if *last == t => *n += 1,
                _ => runs.push((1, t)),
            }
        }
        uleb(&mut body, runs.len() as u64);
        for (n, t) in runs {
            uleb(&mut body, u64::from(n));
            body.push(t as u8);
        }
        body.extend_from_slice(&self.code.bytes);
        body.push(0x0b);
        body
    }

    /// Stores the registers finished instructions wrote.
    fn write_back(&mut self) {
        let mut dirty = self.dirty.clone();
        dirty.sort_unstable();
        dirty.dedup();
        for r in dirty {
            let (off, l) = self.regs[&r];
            self.code.i32_const(0).local_get(l).mem(I64_STORE, 3, off);
        }
    }

    /// Leaves the block: writes registers back and returns `code`, after
    /// storing the exit record fields given.
    fn leave(&mut self, code: ExitCode, pc: u64, next: Option<u64>, info: Option<u32>) {
        self.write_back();
        self.code
            .i32_const(0)
            .i64_const(pc as i64)
            .mem(I64_STORE, 3, EXIT_PC);
        if let Some(next) = next {
            self.code
                .i32_const(0)
                .i64_const(next as i64)
                .mem(I64_STORE, 3, EXIT_NEXT);
        }
        if let Some(info) = info {
            self.code
                .i32_const(0)
                .i32_const(info as i32)
                .mem(I32_STORE, 2, EXIT_INFO);
        }
        self.code.i32_const(code as i32).ret();
    }

    /// A fault at the access of the instruction at `pc` to the address in
    /// local `addr`.
    fn fault(&mut self, pc: u64, addr: u32, write: bool) {
        self.code
            .i32_const(0)
            .local_get(addr)
            .mem(I64_STORE, 3, EXIT_ADDR);
        self.leave(ExitCode::Fault, pc, None, Some(u32::from(write)));
    }

    /// The local holding register `r`'s current value in this instruction.
    fn reg_now(&self, r: u16) -> u32 {
        self.pending.get(&r).copied().unwrap_or(self.regs[&r].1)
    }

    fn stmt(&mut self, stmt: &Stmt, pc: u64, faults: bool) {
        let r = stmt.result;
        match stmt.op {
            Op::Const { ty, bits } => {
                let r = r.expect("const defines a value");
                if ty == Type::I128 {
                    let (lo, hi) = (self.local(ValType::I64), self.local(ValType::I64));
                    self.code.i64_const(bits as u64 as i64).local_set(lo);
                    self.code
                        .i64_const((bits >> 64) as u64 as i64)
                        .local_set(hi);
                    self.values[r.index()] = Some(Slot::Wide(lo, hi));
                } else {
                    match class(ty) {
                        ValType::I64 => self.code.i64_const(bits as u64 as i64),
                        ValType::I32 => self.code.i32_const(bits as u32 as i32),
                    };
                    self.define(r);
                }
            }
            Op::ReadReg { reg, offset, ty } => {
                let l = self.reg_now(reg.0);
                self.code.local_get(l);
                if offset != 0 {
                    self.code.i64_const(i64::from(offset) * 8).op(I64_SHR_U);
                }
                if ty != Type::I64 {
                    self.code.op(I32_WRAP_I64);
                    self.wrap(ty);
                }
                self.define(r.expect("read_reg defines a value"));
            }
            Op::WriteReg { reg, offset, value } => {
                let target = if faults {
                    match self.pending.get(&reg.0) {
                        Some(&t) => t,
                        None => {
                            let t = self.local(ValType::I64);
                            let cur = self.regs[&reg.0].1;
                            self.code.local_get(cur).local_set(t);
                            self.pending.insert(reg.0, t);
                            t
                        }
                    }
                } else {
                    self.dirty.push(reg.0);
                    self.regs[&reg.0].1
                };
                let ty = self.ty(value);
                if offset == 0 && ty == Type::I64 {
                    self.get(value);
                } else {
                    // Merge the bytes into the register.
                    let bits = ty.bits();
                    let shift = u32::from(offset) * 8;
                    let field = if bits == 64 {
                        u64::MAX
                    } else {
                        ((1u64 << bits) - 1) << shift
                    };
                    self.code
                        .local_get(target)
                        .i64_const(!field as i64)
                        .op(I64_AND);
                    self.get64(value);
                    if shift != 0 {
                        self.code.i64_const(i64::from(shift)).op(I64_SHL);
                    }
                    self.code.op(I64_OR);
                }
                self.code.local_set(target);
            }
            Op::Unary { op, arg } => {
                self.unary(op, arg);
                self.define(r.expect("unary defines a value"));
            }
            Op::Binary { op, lhs, rhs } => {
                let r = r.expect("binary defines a value");
                if self.ty(lhs) == Type::I128 {
                    self.ushr128(r, lhs, rhs);
                } else {
                    self.binary(op, lhs, rhs);
                    self.define(r);
                }
            }
            Op::Cmp { cond, lhs, rhs } => {
                self.cmp(cond, lhs, rhs);
                self.define(r.expect("cmp defines a value"));
            }
            Op::Select {
                cond,
                if_true,
                if_false,
            } => {
                self.get(if_true).get(if_false).get(cond);
                self.code.op(SELECT);
                self.define(r.expect("select defines a value"));
            }
            Op::Convert { op, arg, to } => {
                self.convert(r.expect("convert defines a value"), op, arg, to)
            }
            Op::Load { ty, addr, .. } => {
                let a = self.one(addr);
                let v = self.load(pc, a, ty, false);
                self.code.local_get(v);
                if class(ty) == ValType::I32 {
                    self.code.op(I32_WRAP_I64);
                }
                self.define(r.expect("load defines a value"));
            }
            Op::Store { addr, value, .. } => {
                let a = self.one(addr);
                let size = self.ty(value).bits() / 8;
                self.code.local_get(a).i32_const(size as i32);
                self.get64(value);
                self.store_value(pc, a);
            }
            Op::Fence(_) => {}
            Op::AtomicRmw {
                op,
                ty,
                addr,
                value,
                ..
            } => {
                let a = self.one(addr);
                let old64 = self.load(pc, a, ty, true);
                // The value stored, computed on 64-bit zero-extended values.
                let new = self.local(ValType::I64);
                self.atomic(op, ty, old64, value);
                self.code.local_set(new);
                self.code
                    .local_get(a)
                    .i32_const((ty.bits() / 8) as i32)
                    .local_get(new);
                self.store_value(pc, a);
                self.code.local_get(old64);
                if class(ty) == ValType::I32 {
                    self.code.op(I32_WRAP_I64);
                }
                self.define(r.expect("atomic_rmw defines a value"));
            }
            Op::AtomicCas {
                ty,
                addr,
                expected,
                new,
                ..
            } => {
                let a = self.one(addr);
                let old64 = self.load(pc, a, ty, true);
                self.code.local_get(old64);
                self.get64(expected);
                self.code.op(I64_EQ).if_();
                self.code.local_get(a).i32_const((ty.bits() / 8) as i32);
                self.get64(new);
                self.store_value(pc, a);
                self.code.end();
                self.code.local_get(old64);
                if class(ty) == ValType::I32 {
                    self.code.op(I32_WRAP_I64);
                }
                self.define(r.expect("atomic_cas defines a value"));
            }
            Op::TrapIf { cond, kind } => {
                self.get(cond);
                self.code.if_();
                let info = index_of(&TRAP_KINDS, &kind).expect("checked by `supported`");
                self.leave(ExitCode::Trap, pc, None, Some(info));
                self.code.end();
            }
            Op::Float { op, fmt, args, rm } => {
                let r = r.expect("float defines a value");
                let opi = index_of(&FLOAT_OPS, &op).expect("checked by `supported`");
                self.code.i32_const(opi as i32).i32_const(match fmt {
                    FloatFormat::F32 => 0,
                    FloatFormat::F64 => 1,
                });
                for (i, &a) in args.iter().enumerate() {
                    if i < op.arity() {
                        self.get64(a);
                    } else {
                        self.code.i64_const(0);
                    }
                }
                self.get(rm);
                self.code.call(Helper::Float as u32);
                let (lo, hi) = (self.local(ValType::I64), self.local(ValType::I64));
                self.code.local_set(lo);
                self.code
                    .call(Helper::FloatFlags as u32)
                    .op(I64_EXTEND_I32_U)
                    .local_set(hi);
                self.values[r.index()] = Some(Slot::Wide(lo, hi));
            }
            _ => unreachable!("checked by `supported`"),
        }
    }

    /// Calls `load` for a `ty` at the address in local `a`; on a fault,
    /// leaves the block. Returns the local holding the value as an `i64`.
    fn load(&mut self, pc: u64, a: u32, ty: Type, write: bool) -> u32 {
        let v = self.local(ValType::I64);
        self.code
            .local_get(a)
            .i32_const((ty.bits() / 8) as i32)
            .call(Helper::Load as u32)
            .local_tee(v)
            .i64_const(LOAD_FAULT)
            .op(I64_EQ)
            .if_()
            .call(Helper::Faulted as u32)
            .if_();
        self.fault(pc, a, write);
        self.code.end().end();
        v
    }

    /// Calls `store` with the arguments on the stack; on a fault, leaves
    /// the block.
    fn store_value(&mut self, pc: u64, a: u32) {
        self.code.call(Helper::Store as u32).if_();
        self.fault(pc, a, true);
        self.code.end();
    }

    /// Pushes the value an atomic operation stores (as an `i64`), from the
    /// old value in local `old` and the operand `value`.
    fn atomic(&mut self, op: AtomicRmwOp, ty: Type, old: u32, value: Value) {
        let v = self.local(ValType::I64);
        self.get64(value);
        self.code.local_set(v);
        let bits = ty.bits();
        let mask = if bits == 64 {
            -1i64
        } else {
            ((1u64 << bits) - 1) as i64
        };
        // Sign-extends local `l` from `bits` to 64.
        let sext = |c: &mut Code, l: u32| {
            c.local_get(l);
            if bits < 64 {
                let s = i64::from(64 - bits);
                c.i64_const(s).op(I64_SHL).i64_const(s).op(I64_SHR_S);
            }
        };
        match op {
            AtomicRmwOp::Xchg => {
                self.code.local_get(v);
            }
            AtomicRmwOp::Add | AtomicRmwOp::Sub => {
                self.code
                    .local_get(old)
                    .local_get(v)
                    .op(if op == AtomicRmwOp::Add {
                        I64_ADD
                    } else {
                        I64_SUB
                    });
                self.code.i64_const(mask).op(I64_AND);
            }
            AtomicRmwOp::And | AtomicRmwOp::Or | AtomicRmwOp::Xor => {
                self.code.local_get(old).local_get(v).op(match op {
                    AtomicRmwOp::And => I64_AND,
                    AtomicRmwOp::Or => I64_OR,
                    _ => I64_XOR,
                });
            }
            AtomicRmwOp::SMin | AtomicRmwOp::SMax => {
                self.code.local_get(old).local_get(v);
                sext(&mut self.code, old);
                sext(&mut self.code, v);
                self.code.op(if op == AtomicRmwOp::SMin {
                    I64_LE_S
                } else {
                    I64_GE_S
                });
                self.code.op(SELECT);
            }
            AtomicRmwOp::UMin | AtomicRmwOp::UMax => {
                self.code
                    .local_get(old)
                    .local_get(v)
                    .local_get(old)
                    .local_get(v)
                    .op(if op == AtomicRmwOp::UMin {
                        I64_LE_U
                    } else {
                        I64_GE_U
                    })
                    .op(SELECT);
            }
        }
    }

    fn unary(&mut self, op: UnaryOp, arg: Value) {
        let ty = self.ty(arg);
        let wide = class(ty) == ValType::I64;
        let bits = ty.bits();
        match op {
            UnaryOp::Not => {
                self.get(arg);
                if wide {
                    self.code.i64_const(-1).op(I64_XOR);
                } else {
                    self.code.i32_const(-1).op(I32_XOR);
                    self.wrap(ty);
                }
            }
            UnaryOp::Neg => {
                if wide {
                    self.code.i64_const(0);
                    self.get(arg);
                    self.code.op(I64_SUB);
                } else {
                    self.code.i32_const(0);
                    self.get(arg);
                    self.code.op(I32_SUB);
                    self.wrap(ty);
                }
            }
            UnaryOp::Clz => {
                self.get(arg);
                if wide {
                    self.code.op(I64_CLZ);
                } else {
                    self.code.op(I32_CLZ);
                    if bits < 32 {
                        self.code.i32_const(32 - bits as i32).op(I32_SUB);
                    }
                }
            }
            UnaryOp::Ctz => {
                self.get(arg);
                if wide {
                    self.code.op(I64_CTZ);
                } else {
                    if bits < 32 {
                        // A bit just above the width: ctz of 0 is the width.
                        self.code.i32_const(1 << bits).op(I32_OR);
                    }
                    self.code.op(I32_CTZ);
                }
            }
            UnaryOp::Popcnt => {
                self.get(arg);
                self.code.op(if wide { I64_POPCNT } else { I32_POPCNT });
            }
            UnaryOp::Bswap => {
                let x = self.one(arg);
                if wide {
                    // Swap bytes, then 16-bit halves, then 32-bit halves.
                    let t = self.local(ValType::I64);
                    self.code.local_get(x).local_set(t);
                    for (shift, m) in [(8, 0x00ff_00ff_00ff_00ffu64), (16, 0x0000_ffff_0000_ffff)] {
                        self.code
                            .local_get(t)
                            .i64_const(shift)
                            .op(I64_SHR_U)
                            .i64_const(m as i64)
                            .op(I64_AND)
                            .local_get(t)
                            .i64_const(m as i64)
                            .op(I64_AND)
                            .i64_const(shift)
                            .op(I64_SHL)
                            .op(I64_OR)
                            .local_set(t);
                    }
                    self.code.local_get(t).i64_const(32).op(I64_ROTL);
                } else {
                    // Reverse four bytes, then shift down for narrower types.
                    let t = self.local(ValType::I32);
                    self.code
                        .local_get(x)
                        .i32_const(8)
                        .op(I32_SHR_U)
                        .i32_const(0x00ff_00ff)
                        .op(I32_AND)
                        .local_get(x)
                        .i32_const(0x00ff_00ff)
                        .op(I32_AND)
                        .i32_const(8)
                        .op(I32_SHL)
                        .op(I32_OR)
                        .local_set(t)
                        .local_get(t)
                        .i32_const(16)
                        .op(I32_ROTL);
                    if bits < 32 {
                        self.code.i32_const(32 - bits as i32).op(I32_SHR_U);
                    }
                }
            }
        }
    }

    /// Pushes a shift amount, converted to the class of `ty` (only its low
    /// bits matter: amounts are taken modulo the width).
    fn amount(&mut self, rhs: Value, ty: Type) {
        self.get(rhs);
        match (class(ty), class(self.ty(rhs))) {
            (ValType::I64, ValType::I32) => {
                self.code.op(I64_EXTEND_I32_U);
            }
            (ValType::I32, ValType::I64) => {
                self.code.op(I32_WRAP_I64);
            }
            _ => {}
        }
        let bits = ty.bits();
        if bits < 32 {
            self.code.i32_const(bits as i32 - 1).op(I32_AND);
        }
    }

    fn binary(&mut self, op: BinaryOp, lhs: Value, rhs: Value) {
        let ty = self.ty(lhs);
        let wide = class(ty) == ValType::I64;
        let bits = ty.bits();
        let pick = |a: u8, b: u8| if wide { b } else { a };
        match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul => {
                self.get(lhs).get(rhs);
                self.code.op(match op {
                    BinaryOp::Add => pick(I32_ADD, I64_ADD),
                    BinaryOp::Sub => pick(I32_SUB, I64_SUB),
                    _ => pick(I32_MUL, I64_MUL),
                });
                if !wide {
                    self.wrap(ty);
                }
            }
            BinaryOp::And | BinaryOp::Or | BinaryOp::Xor => {
                self.get(lhs).get(rhs);
                self.code.op(match op {
                    BinaryOp::And => pick(I32_AND, I64_AND),
                    BinaryOp::Or => pick(I32_OR, I64_OR),
                    _ => pick(I32_XOR, I64_XOR),
                });
            }
            BinaryOp::UDiv | BinaryOp::URem => {
                self.get(lhs).get(rhs);
                self.code.op(match (op, wide) {
                    (BinaryOp::UDiv, false) => I32_DIV_U,
                    (BinaryOp::UDiv, true) => I64_DIV_U,
                    (_, false) => I32_REM_U,
                    (_, true) => I64_REM_U,
                });
            }
            BinaryOp::SDiv | BinaryOp::SRem => {
                self.get(lhs);
                self.sext32(ty);
                self.get(rhs);
                self.sext32(ty);
                self.code.op(match (op, wide) {
                    (BinaryOp::SDiv, false) => I32_DIV_S,
                    (BinaryOp::SDiv, true) => I64_DIV_S,
                    (_, false) => I32_REM_S,
                    (_, true) => I64_REM_S,
                });
                if !wide {
                    self.wrap(ty);
                }
            }
            BinaryOp::Shl | BinaryOp::UShr | BinaryOp::SShr | BinaryOp::Rotl | BinaryOp::Rotr
                if wide || bits == 32 =>
            {
                self.get(lhs);
                self.amount(rhs, ty);
                self.code.op(match op {
                    BinaryOp::Shl => pick(I32_SHL, I64_SHL),
                    BinaryOp::UShr => pick(I32_SHR_U, I64_SHR_U),
                    BinaryOp::SShr => pick(I32_SHR_S, I64_SHR_S),
                    BinaryOp::Rotl => pick(I32_ROTL, I64_ROTL),
                    _ => pick(I32_ROTR, I64_ROTR),
                });
            }
            BinaryOp::Shl | BinaryOp::UShr | BinaryOp::SShr => {
                // i8, i16 (and bool, never shifted by the lifter).
                self.get(lhs);
                if op == BinaryOp::SShr {
                    self.sext32(ty);
                }
                self.amount(rhs, ty);
                self.code.op(match op {
                    BinaryOp::Shl => I32_SHL,
                    BinaryOp::UShr => I32_SHR_U,
                    _ => I32_SHR_S,
                });
                self.wrap(ty);
            }
            BinaryOp::Rotl | BinaryOp::Rotr => {
                // Narrow rotation: (x << n | x >> (bits - n)) & mask, with n
                // already reduced modulo the width.
                let n = self.local(ValType::I32);
                self.amount(rhs, ty);
                self.code.local_set(n);
                let (first, second) = if op == BinaryOp::Rotl {
                    (I32_SHL, I32_SHR_U)
                } else {
                    (I32_SHR_U, I32_SHL)
                };
                self.get(lhs);
                self.code.local_get(n).op(first);
                self.get(lhs);
                self.code
                    .i32_const(bits as i32)
                    .local_get(n)
                    .op(I32_SUB)
                    .op(second)
                    .op(I32_OR);
                self.wrap(ty);
            }
            BinaryOp::UMulHi | BinaryOp::SMulHi | BinaryOp::SUMulHi => {
                if wide {
                    self.mulhi64(op, lhs, rhs);
                } else {
                    // Exact in 64 bits: extend, multiply, take the top half.
                    let (sl, sr) = match op {
                        BinaryOp::UMulHi => (false, false),
                        BinaryOp::SMulHi => (true, true),
                        _ => (true, false),
                    };
                    for (v, signed) in [(lhs, sl), (rhs, sr)] {
                        self.get(v);
                        if signed {
                            self.sext32(ty);
                            self.code.op(I64_EXTEND_I32_S);
                        } else {
                            self.code.op(I64_EXTEND_I32_U);
                        }
                    }
                    self.code
                        .op(I64_MUL)
                        .i64_const(i64::from(bits))
                        .op(I64_SHR_U)
                        .op(I32_WRAP_I64);
                    self.wrap(ty);
                }
            }
        }
    }

    /// Sign-extends the narrow value on the stack to its class (`i8` and
    /// `i16` to `i32`; others are already full width).
    fn sext32(&mut self, ty: Type) {
        match ty {
            Type::I8 => {
                self.code.op(I32_EXTEND8_S);
            }
            Type::I16 => {
                self.code.op(I32_EXTEND16_S);
            }
            Type::Bool => {
                self.code
                    .i32_const(31)
                    .op(I32_SHL)
                    .i32_const(31)
                    .op(I32_SHR_S);
            }
            _ => {}
        }
    }

    /// The high 64 bits of a 64×64 product, from 32-bit halves.
    fn mulhi64(&mut self, op: BinaryOp, lhs: Value, rhs: Value) {
        let (a, b) = (self.one(lhs), self.one(rhs));
        let t: [u32; 6] = core::array::from_fn(|_| self.local(ValType::I64));
        let [al, ah, bl, bh, lh, hl] = t;
        let c = &mut self.code;
        c.local_get(a)
            .i64_const(0xffff_ffff)
            .op(I64_AND)
            .local_set(al);
        c.local_get(a).i64_const(32).op(I64_SHR_U).local_set(ah);
        c.local_get(b)
            .i64_const(0xffff_ffff)
            .op(I64_AND)
            .local_set(bl);
        c.local_get(b).i64_const(32).op(I64_SHR_U).local_set(bh);
        c.local_get(al).local_get(bh).op(I64_MUL).local_set(lh);
        c.local_get(ah).local_get(bl).op(I64_MUL).local_set(hl);
        // hi = ah*bh + lh>>32 + hl>>32 + (al*bl>>32 + lh&m + hl&m) >> 32
        c.local_get(ah).local_get(bh).op(I64_MUL);
        c.local_get(lh).i64_const(32).op(I64_SHR_U).op(I64_ADD);
        c.local_get(hl).i64_const(32).op(I64_SHR_U).op(I64_ADD);
        c.local_get(al)
            .local_get(bl)
            .op(I64_MUL)
            .i64_const(32)
            .op(I64_SHR_U);
        c.local_get(lh)
            .i64_const(0xffff_ffff)
            .op(I64_AND)
            .op(I64_ADD);
        c.local_get(hl)
            .i64_const(0xffff_ffff)
            .op(I64_AND)
            .op(I64_ADD);
        c.i64_const(32).op(I64_SHR_U).op(I64_ADD);
        // Signed corrections: minus b if a < 0, minus a if b < 0.
        if matches!(op, BinaryOp::SMulHi | BinaryOp::SUMulHi) {
            c.local_get(b)
                .i64_const(0)
                .local_get(a)
                .i64_const(0)
                .op(I64_LT_S)
                .op(SELECT)
                .op(I64_SUB);
        }
        if op == BinaryOp::SMulHi {
            c.local_get(a)
                .i64_const(0)
                .local_get(b)
                .i64_const(0)
                .op(I64_LT_S)
                .op(SELECT)
                .op(I64_SUB);
        }
    }

    /// `ushr` of an `i128` by a constant, the only 128-bit arithmetic the
    /// lifter emits (to take a float result's flags).
    fn ushr128(&mut self, r: Value, lhs: Value, rhs: Value) {
        let n = (self.consts[rhs.index()].expect("checked by `supported`") % 128) as i64;
        let (lo, hi) = self.wide(lhs);
        let (nlo, nhi) = (self.local(ValType::I64), self.local(ValType::I64));
        let c = &mut self.code;
        if n == 0 {
            c.local_get(lo).local_set(nlo).local_get(hi).local_set(nhi);
        } else if n >= 64 {
            c.local_get(hi)
                .i64_const(n - 64)
                .op(I64_SHR_U)
                .local_set(nlo);
            c.i64_const(0).local_set(nhi);
        } else {
            c.local_get(lo).i64_const(n).op(I64_SHR_U);
            c.local_get(hi)
                .i64_const(64 - n)
                .op(I64_SHL)
                .op(I64_OR)
                .local_set(nlo);
            c.local_get(hi).i64_const(n).op(I64_SHR_U).local_set(nhi);
        }
        self.values[r.index()] = Some(Slot::Wide(nlo, nhi));
    }

    fn cmp(&mut self, cond: IntCC, lhs: Value, rhs: Value) {
        let ty = self.ty(lhs);
        let wide = class(ty) == ValType::I64;
        let signed = matches!(cond, IntCC::SLt | IntCC::SLe | IntCC::SGt | IntCC::SGe);
        self.get(lhs);
        if signed {
            self.sext32(ty);
        }
        self.get(rhs);
        if signed {
            self.sext32(ty);
        }
        let (n, w) = match cond {
            IntCC::Eq => (I32_EQ, I64_EQ),
            IntCC::Ne => (I32_NE, I64_NE),
            IntCC::SLt => (I32_LT_S, I64_LT_S),
            IntCC::SLe => (I32_LE_S, I64_LE_S),
            IntCC::SGt => (I32_GT_S, I64_GT_S),
            IntCC::SGe => (I32_GE_S, I64_GE_S),
            IntCC::ULt => (I32_LT_U, I64_LT_U),
            IntCC::ULe => (I32_LE_U, I64_LE_U),
            IntCC::UGt => (I32_GT_U, I64_GT_U),
            IntCC::UGe => (I32_GE_U, I64_GE_U),
        };
        self.code.op(if wide { w } else { n });
    }

    fn convert(&mut self, r: Value, op: ConvertOp, arg: Value, to: Type) {
        let from = self.ty(arg);
        if to == Type::I128 {
            // Widening to 128 bits: low half, then the high half.
            let (lo, hi) = (self.local(ValType::I64), self.local(ValType::I64));
            self.get(arg);
            if op == ConvertOp::Sext {
                self.sext32(from);
                if class(from) == ValType::I32 {
                    self.code.op(I64_EXTEND_I32_S);
                }
                self.code
                    .local_tee(lo)
                    .i64_const(63)
                    .op(I64_SHR_S)
                    .local_set(hi);
            } else {
                if class(from) == ValType::I32 {
                    self.code.op(I64_EXTEND_I32_U);
                }
                self.code.local_set(lo).i64_const(0).local_set(hi);
            }
            self.values[r.index()] = Some(Slot::Wide(lo, hi));
            return;
        }
        if from == Type::I128 {
            // Only truncation narrows a 128-bit value.
            let (lo, _) = self.wide(arg);
            self.code.local_get(lo);
            if to != Type::I64 {
                self.code.op(I32_WRAP_I64);
                self.wrap(to);
            }
            self.define(r);
            return;
        }
        self.get(arg);
        match op {
            ConvertOp::Zext => {
                if class(to) == ValType::I64 && class(from) == ValType::I32 {
                    self.code.op(I64_EXTEND_I32_U);
                }
            }
            ConvertOp::Sext => {
                self.sext32(from);
                if class(to) == ValType::I64 {
                    if class(from) == ValType::I32 {
                        self.code.op(I64_EXTEND_I32_S);
                    }
                } else {
                    self.wrap(to);
                }
            }
            ConvertOp::Trunc => {
                if class(from) == ValType::I64 && class(to) == ValType::I32 {
                    self.code.op(I32_WRAP_I64);
                }
                if class(to) == ValType::I32 {
                    self.wrap(to);
                }
            }
        }
        self.define(r);
    }

    /// Jumps to the block at constant `target`: through its lookup entry,
    /// if the budget allows and the entry holds it.
    fn chain(&mut self, target: u64) {
        let entry = lookup_index(target) * 16;
        self.code
            .i32_const(0)
            .mem(I64_LOAD, 3, BUDGET)
            .i64_const(0)
            .op(I64_GT_S)
            .if_()
            .local_get(CTX)
            .mem(I64_LOAD, 3, entry)
            .i64_const(target as i64)
            .op(I64_EQ)
            .if_()
            .local_get(CTX)
            .local_get(CTX)
            .mem(I32_LOAD, 2, entry + 8)
            .return_call_indirect(self.block_ty)
            .end()
            .end();
        self.code
            .i32_const(0)
            .i64_const(target as i64)
            .mem(I64_STORE, 3, EXIT_PC)
            .i32_const(ExitCode::Lookup as i32)
            .ret();
    }

    fn terminator(&mut self) {
        match self.block.terminator {
            Terminator::Jump { target, .. } => {
                self.write_back();
                self.chain(target);
            }
            Terminator::Branch {
                cond,
                taken,
                not_taken,
            } => {
                self.write_back();
                self.get(cond);
                self.code.if_();
                self.chain(taken);
                self.code.end();
                self.chain(not_taken);
            }
            Terminator::JumpIndirect { target, .. } => {
                self.write_back();
                let t = self.one(target);
                let entry = self.local(ValType::I32);
                // entry = ctx + lookup_index(t) * 16
                self.code
                    .local_get(t)
                    .i64_const(1)
                    .op(I64_SHR_U)
                    .local_get(t)
                    .i64_const(15)
                    .op(I64_SHR_U)
                    .op(I64_XOR)
                    .op(I32_WRAP_I64)
                    .i32_const(LOOKUP_ENTRIES as i32 - 1)
                    .op(I32_AND)
                    .i32_const(4)
                    .op(I32_SHL)
                    .local_get(CTX)
                    .op(I32_ADD)
                    .local_set(entry);
                self.code
                    .i32_const(0)
                    .mem(I64_LOAD, 3, BUDGET)
                    .i64_const(0)
                    .op(I64_GT_S)
                    .if_()
                    .local_get(entry)
                    .mem(I64_LOAD, 3, 0)
                    .local_get(t)
                    .op(I64_EQ)
                    .if_()
                    .local_get(CTX)
                    .local_get(entry)
                    .mem(I32_LOAD, 2, 8)
                    .return_call_indirect(self.block_ty)
                    .end()
                    .end();
                self.code
                    .i32_const(0)
                    .local_get(t)
                    .mem(I64_STORE, 3, EXIT_PC)
                    .i32_const(ExitCode::Lookup as i32)
                    .ret();
            }
            Terminator::Exit {
                reason,
                pc,
                next_pc,
            } => {
                let info = index_of(&EXIT_REASONS, &reason).expect("checked by `supported`");
                self.leave(ExitCode::Exit, pc, Some(next_pc), Some(info));
            }
            Terminator::Trap { kind, pc } => {
                let info = index_of(&TRAP_KINDS, &kind).expect("checked by `supported`");
                self.leave(ExitCode::Trap, pc, None, Some(info));
            }
            _ => unreachable!("checked by `supported`"),
        }
    }
}
