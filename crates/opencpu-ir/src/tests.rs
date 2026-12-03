extern crate std;

use alloc::vec;
use std::string::ToString;

use crate::*;

static RV: [RegInfo; 4] = [
    RegInfo {
        name: "zero",
        size: 8,
    },
    RegInfo {
        name: "sp",
        size: 8,
    },
    RegInfo {
        name: "a0",
        size: 8,
    },
    RegInfo {
        name: "a1",
        size: 8,
    },
];
const SP: RegId = RegId(1);
const A0: RegId = RegId(2);
const A1: RegId = RegId(3);

static X86: [RegInfo; 1] = [RegInfo {
    name: "rax",
    size: 8,
}];
const RAX: RegId = RegId(0);

/// A hand-lifted RV64 loop body:
///
/// ```text
/// 0x1000: lw    a0, 8(sp)
/// 0x1004: addiw a0, a0, -1
/// 0x1008: bne   a0, zero, -8
/// ```
fn rv64_loop() -> Block {
    let mut b = BlockBuilder::new(&RV, 0x1000);

    b.begin_inst(0x1000, 4);
    let sp = b.read_reg(SP, Type::I64);
    let off = b.iconst(Type::I64, 8);
    let addr = b.binary(BinaryOp::Add, sp, off);
    let word = b.load(Type::I32, addr, MemFlags::LITTLE);
    let value = b.sext(word, Type::I64);
    b.write_reg(A0, value);

    b.begin_inst(0x1004, 4);
    let a0 = b.read_reg(A0, Type::I32);
    let minus_one = b.iconst(Type::I32, -1);
    let sum = b.binary(BinaryOp::Add, a0, minus_one);
    let wide = b.sext(sum, Type::I64);
    b.write_reg(A0, wide);

    b.begin_inst(0x1008, 4);
    let a0 = b.read_reg(A0, Type::I64);
    let zero = b.iconst(Type::I64, 0);
    let ne = b.cmp(IntCC::Ne, a0, zero);
    b.finish(Terminator::Branch {
        cond: ne,
        taken: 0x1000,
        not_taken: 0x100c,
    })
}

#[test]
fn text_format() {
    let expected = "\
block 0x1000 {
  0x1000 (4):
    v0 = read_reg.i64 sp
    v1 = const.i64 0x8
    v2 = add v0, v1
    v3 = load.i32 v2 le
    v4 = sext.i64 v3
    write_reg a0, v4
  0x1004 (4):
    v5 = read_reg.i32 a0
    v6 = const.i32 0xffffffff
    v7 = add v5, v6
    v8 = sext.i64 v7
    write_reg a0, v8
  0x1008 (4):
    v9 = read_reg.i64 a0
    v10 = const.i64 0x0
    v11 = cmp ne v9, v10
  branch v11, 0x1000, 0x100c
}";
    let block = rv64_loop();
    assert_eq!(block.to_string(), expected);
    assert_eq!(block.validate(), Ok(()));
    assert_eq!(block.stmts().count(), 14);
}

#[test]
fn riscv_division_by_zero_with_select() {
    // divu a0, a0, a1: a zero divisor gives all ones. The divisor is made safe
    // before the division, since UDiv by zero violates its precondition.
    let mut b = BlockBuilder::new(&RV, 0x2000);
    b.begin_inst(0x2000, 4);
    let n = b.read_reg(A0, Type::I64);
    let d = b.read_reg(A1, Type::I64);
    let zero = b.iconst(Type::I64, 0);
    let one = b.iconst(Type::I64, 1);
    let all_ones = b.iconst(Type::I64, -1);
    let is_zero = b.cmp(IntCC::Eq, d, zero);
    let safe_d = b.select(is_zero, one, d);
    let q = b.binary(BinaryOp::UDiv, n, safe_d);
    let result = b.select(is_zero, all_ones, q);
    b.write_reg(A0, result);
    let block = b.finish(Terminator::Jump {
        target: 0x2004,
        hint: JumpHint::None,
    });
    assert_eq!(block.validate(), Ok(()));
    assert_eq!(block.value_type(is_zero), Type::Bool);
}

#[test]
fn sub_register_access() {
    // x86 `mov ah, 1`: one byte at offset 1 of rax.
    let mut b = BlockBuilder::new(&X86, 0);
    b.begin_inst(0, 2);
    let one = b.iconst(Type::I8, 1);
    b.write_reg_at(RAX, 1, one);
    let ah = b.read_reg_at(RAX, 1, Type::I8);
    let block = b.finish(Terminator::Trap {
        kind: TrapKind::IllegalInstruction,
        pc: 2,
    });
    assert_eq!(block.validate(), Ok(()));
    assert!(
        block
            .to_string()
            .contains(&std::format!("write_reg rax[1], {one}"))
    );
    assert!(
        block
            .to_string()
            .contains(&std::format!("{ah} = read_reg.i8 rax[1]"))
    );
}

#[test]
fn constants_are_truncated_to_their_type() {
    let mut b = BlockBuilder::new(&RV, 0);
    b.begin_inst(0, 4);
    b.iconst(Type::I32, -1);
    b.iconst(Type::I128, -1);
    b.bool_const(true);
    let block = b.finish(Terminator::Jump {
        target: 4,
        hint: JumpHint::None,
    });
    let bits: std::vec::Vec<u128> = block
        .stmts()
        .map(|s| match s.op {
            Op::Const { bits, .. } => bits,
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(bits, [0xffff_ffff, u128::MAX, 1]);
}

#[test]
fn empty_block_traps() {
    // Decoding failed at the block's first instruction.
    let block = BlockBuilder::new(&RV, 0x3000).finish(Terminator::Trap {
        kind: TrapKind::IllegalInstruction,
        pc: 0x3000,
    });
    assert_eq!(block.validate(), Ok(()));
    assert_eq!(
        block.to_string(),
        "block 0x3000 {\n  trap illegal_instruction pc=0x3000\n}"
    );
}

#[test]
#[should_panic(expected = "has type i32, expected the type of the left operand")]
fn builder_rejects_mismatched_operands() {
    let mut b = BlockBuilder::new(&RV, 0);
    b.begin_inst(0, 4);
    let x = b.iconst(Type::I64, 1);
    let y = b.iconst(Type::I32, 1);
    b.binary(BinaryOp::Add, x, y);
}

#[test]
#[should_panic(expected = "outside register")]
fn builder_rejects_out_of_bounds_register_access() {
    let mut b = BlockBuilder::new(&X86, 0);
    b.begin_inst(0, 1);
    b.read_reg_at(RAX, 4, Type::I64);
}

#[test]
#[should_panic(expected = "invalid conversion zext from i64 to i32")]
fn builder_rejects_narrowing_zext() {
    let mut b = BlockBuilder::new(&RV, 0);
    b.begin_inst(0, 4);
    let x = b.iconst(Type::I64, 1);
    b.zext(x, Type::I32);
}

#[test]
#[should_panic(expected = "begin_inst must be called")]
fn builder_requires_an_instruction() {
    BlockBuilder::new(&RV, 0).iconst(Type::I64, 1);
}

#[test]
#[should_panic(expected = "invalid terminator")]
fn builder_rejects_non_bool_branch() {
    let mut b = BlockBuilder::new(&RV, 0);
    b.begin_inst(0, 4);
    let x = b.iconst(Type::I64, 1);
    b.finish(Terminator::Branch {
        cond: x,
        taken: 0,
        not_taken: 4,
    });
}

#[test]
fn shifts_accept_any_integer_amount() {
    let mut b = BlockBuilder::new(&RV, 0);
    b.begin_inst(0, 4);
    let x = b.iconst(Type::I64, 1);
    let amount = b.iconst(Type::I8, 3);
    let y = b.binary(BinaryOp::Shl, x, amount);
    assert_eq!(b.value_type(y), Type::I64);
}

fn jump() -> Terminator {
    Terminator::Jump {
        target: 4,
        hint: JumpHint::None,
    }
}

fn hand_block(values: std::vec::Vec<Type>, stmts: std::vec::Vec<Stmt>) -> Block {
    Block {
        start: 0,
        regs: &RV,
        values,
        insts: vec![GuestInst {
            addr: 0,
            len: 4,
            stmts,
        }],
        terminator: jump(),
    }
}

fn konst(result: u32, ty: Type, bits: u128) -> Stmt {
    Stmt {
        result: Some(Value(result)),
        op: Op::Const { ty, bits },
    }
}

#[test]
fn validate_finds_errors_in_hand_built_blocks() {
    let kind = |b: Block| b.validate().unwrap_err().kind;

    // Use before definition.
    let use_first = hand_block(
        vec![Type::I64],
        vec![
            Stmt {
                result: None,
                op: Op::WriteReg {
                    reg: A0,
                    offset: 0,
                    value: Value(0),
                },
            },
            konst(0, Type::I64, 1),
        ],
    );
    assert_eq!(kind(use_first), ErrorKind::UndefinedValue(Value(0)));

    // Values numbered out of order.
    let skipped = hand_block(vec![Type::I64, Type::I64], vec![konst(1, Type::I64, 1)]);
    assert_eq!(kind(skipped), ErrorKind::BadResult);

    // Recorded type differs from the operation's.
    let wrong_type = hand_block(vec![Type::I32], vec![konst(0, Type::I64, 1)]);
    assert_eq!(kind(wrong_type), ErrorKind::BadResult);

    // Declared values that nothing defines.
    let unused = hand_block(vec![Type::I64], vec![]);
    assert_eq!(kind(unused), ErrorKind::UnusedValueSlots);

    // Constant wider than its type.
    let wide = hand_block(vec![Type::I8], vec![konst(0, Type::I8, 0x100)]);
    assert_eq!(
        kind(wide),
        ErrorKind::ConstOutOfRange {
            ty: Type::I8,
            bits: 0x100
        }
    );

    // First instruction not at the block start.
    let mut moved = hand_block(vec![], vec![]);
    moved.start = 8;
    assert_eq!(kind(moved), ErrorKind::BadInstruction);

    // Indirect jump to a non-i64 value.
    let mut indirect = hand_block(vec![Type::I32], vec![konst(0, Type::I32, 1)]);
    indirect.terminator = Terminator::JumpIndirect {
        target: Value(0),
        hint: JumpHint::Return,
    };
    let err = indirect.validate().unwrap_err();
    assert_eq!(err.addr, None);
    assert!(matches!(
        err.kind,
        ErrorKind::WrongType {
            expected: "i64",
            ..
        }
    ));
}

#[test]
fn error_messages_name_the_location() {
    let block = hand_block(vec![Type::I8], vec![konst(0, Type::I8, 0x100)]);
    assert_eq!(
        block.validate().unwrap_err().to_string(),
        "at 0x0, statement 0: constant 0x100 does not fit in i8"
    );
}
