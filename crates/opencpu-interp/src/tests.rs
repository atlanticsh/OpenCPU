use opencpu_ir::{
    BinaryOp, BlockBuilder, Endian, ExitReason, IntCC, JumpHint, MemFlags, RegId, RegInfo,
    Terminator, TrapKind, Type,
};

use crate::*;

static REGS: [RegInfo; 2] = [
    RegInfo { name: "a", size: 8 },
    RegInfo { name: "b", size: 8 },
];
const A: RegId = RegId(0);
const B: RegId = RegId(1);

fn run(block: &opencpu_ir::Block, regs: &mut RegFile, mem: &mut FlatMemory) -> BlockExit {
    Interpreter::new().run(block, regs, mem).unwrap()
}

#[test]
fn loop_body_and_branch() {
    // a = a + b; if a < 100 goto 0 else goto 4
    let mut bb = BlockBuilder::new(&REGS, 0);
    bb.begin_inst(0, 4);
    let a = bb.read_reg(A, Type::I64);
    let b = bb.read_reg(B, Type::I64);
    let sum = bb.binary(BinaryOp::Add, a, b);
    bb.write_reg(A, sum);
    let limit = bb.iconst(Type::I64, 100);
    let lt = bb.cmp(IntCC::SLt, sum, limit);
    let block = bb.finish(Terminator::Branch {
        cond: lt,
        taken: 0,
        not_taken: 4,
    });

    let mut regs = RegFile::new(&REGS);
    regs.set(B, 30);
    let mut mem = FlatMemory::new(0, 0);
    let mut exits = alloc::vec::Vec::new();
    loop {
        let exit = run(&block, &mut regs, &mut mem);
        exits.push(exit);
        if exit == BlockExit::Jump(4) {
            break;
        }
    }
    assert_eq!(regs.get(A), 120);
    assert_eq!(exits.len(), 4);
}

#[test]
fn sub_register_write_keeps_other_bytes() {
    let mut bb = BlockBuilder::new(&REGS, 0);
    bb.begin_inst(0, 2);
    let x = bb.iconst(Type::I8, 0xab);
    bb.write_reg_at(A, 1, x);
    let block = bb.finish(Terminator::Jump {
        target: 2,
        hint: JumpHint::None,
    });
    let mut regs = RegFile::new(&REGS);
    regs.set(A, 0x1122_3344_5566_7788);
    run(&block, &mut regs, &mut FlatMemory::new(0, 0));
    assert_eq!(regs.get(A), 0x1122_3344_5566_ab88);
}

#[test]
fn memory_endianness() {
    let mut bb = BlockBuilder::new(&REGS, 0);
    bb.begin_inst(0, 4);
    let addr = bb.iconst(Type::I64, 0x100);
    let v = bb.iconst(Type::I32, 0x1122_3344);
    bb.store(addr, v, MemFlags::LITTLE);
    let big = MemFlags {
        endian: Endian::Big,
        align: 4,
    };
    let back = bb.load(Type::I32, addr, big);
    let back = bb.zext(back, Type::I64);
    bb.write_reg(A, back);
    let block = bb.finish(Terminator::Jump {
        target: 4,
        hint: JumpHint::None,
    });
    let mut regs = RegFile::new(&REGS);
    let mut mem = FlatMemory::new(0x100, 16);
    run(&block, &mut regs, &mut mem);
    assert_eq!(&mem.as_slice()[..4], &[0x44, 0x33, 0x22, 0x11]);
    assert_eq!(regs.get(A), 0x4433_2211);
}

#[test]
fn faults_are_precise() {
    // Instruction 0 writes a; instruction 1 writes b, then faults on a load.
    let mut bb = BlockBuilder::new(&REGS, 0x40);
    bb.begin_inst(0x40, 4);
    let one = bb.iconst(Type::I64, 1);
    bb.write_reg(A, one);
    bb.begin_inst(0x44, 4);
    let two = bb.iconst(Type::I64, 2);
    bb.write_reg(B, two);
    let bad = bb.iconst(Type::I64, 0xdead_0000);
    bb.load(Type::I64, bad, MemFlags::LITTLE);
    let block = bb.finish(Terminator::Jump {
        target: 0x48,
        hint: JumpHint::None,
    });

    let mut regs = RegFile::new(&REGS);
    regs.set(B, 7);
    let exit = run(&block, &mut regs, &mut FlatMemory::new(0, 64));
    assert_eq!(
        exit,
        BlockExit::MemoryFault {
            pc: 0x44,
            addr: 0xdead_0000,
            write: false
        }
    );
    assert_eq!(regs.get(A), 1, "earlier instruction completed");
    assert_eq!(regs.get(B), 7, "faulting instruction undone");
}

#[test]
fn trap_if_and_exit() {
    let mut bb = BlockBuilder::new(&REGS, 0);
    bb.begin_inst(0, 4);
    let a = bb.read_reg(A, Type::I64);
    let zero = bb.iconst(Type::I64, 0);
    let is_zero = bb.cmp(IntCC::Eq, a, zero);
    bb.trap_if(is_zero, TrapKind::DivideError);
    let block = bb.finish(Terminator::Exit {
        reason: ExitReason::Syscall,
        pc: 0,
        next_pc: 4,
    });

    let mut regs = RegFile::new(&REGS);
    let mut mem = FlatMemory::new(0, 0);
    assert_eq!(
        run(&block, &mut regs, &mut mem),
        BlockExit::Trap {
            kind: TrapKind::DivideError,
            pc: 0
        }
    );
    regs.set(A, 5);
    assert_eq!(
        run(&block, &mut regs, &mut mem),
        BlockExit::Exit {
            reason: ExitReason::Syscall,
            pc: 0,
            next_pc: 4
        }
    );
}

#[test]
fn division_precondition_is_an_error() {
    let mut bb = BlockBuilder::new(&REGS, 0);
    bb.begin_inst(0, 4);
    let a = bb.read_reg(A, Type::I64);
    let b = bb.read_reg(B, Type::I64);
    bb.binary(BinaryOp::UDiv, a, b);
    let block = bb.finish(Terminator::Jump {
        target: 4,
        hint: JumpHint::None,
    });
    let err = Interpreter::new()
        .run(&block, &mut RegFile::new(&REGS), &mut FlatMemory::new(0, 0))
        .unwrap_err();
    assert_eq!(err, InterpError::DivisionPrecondition { pc: 0 });
}

#[test]
fn register_file_must_match() {
    static OTHER: [RegInfo; 1] = [RegInfo { name: "x", size: 4 }];
    let block = BlockBuilder::new(&REGS, 0).finish(Terminator::Jump {
        target: 0,
        hint: JumpHint::None,
    });
    let err = Interpreter::new()
        .run(
            &block,
            &mut RegFile::new(&OTHER),
            &mut FlatMemory::new(0, 0),
        )
        .unwrap_err();
    assert_eq!(err, InterpError::RegisterFileMismatch);
}

#[test]
fn atomics() {
    use opencpu_ir::{AtomicRmwOp, MemOrder};
    // a = fetch_add([0x10], 5); b = cas([0x10], 12, 100) (succeeds: 7 + 5)
    let mut bb = BlockBuilder::new(&REGS, 0);
    bb.begin_inst(0, 4);
    let addr = bb.iconst(Type::I64, 0x10);
    let five = bb.iconst(Type::I64, 5);
    let old = bb.atomic_rmw(
        AtomicRmwOp::Add,
        Type::I64,
        addr,
        five,
        MemFlags::LITTLE,
        MemOrder::SeqCst,
    );
    bb.write_reg(A, old);
    let expected = bb.iconst(Type::I64, 12);
    let new = bb.iconst(Type::I64, 100);
    let seen = bb.atomic_cas(
        Type::I64,
        addr,
        expected,
        new,
        MemFlags::LITTLE,
        MemOrder::AcqRel,
    );
    bb.write_reg(B, seen);
    let block = bb.finish(Terminator::Jump {
        target: 4,
        hint: JumpHint::None,
    });

    let mut regs = RegFile::new(&REGS);
    let mut mem = FlatMemory::new(0, 32);
    mem.as_mut_slice()[0x10] = 7;
    run(&block, &mut regs, &mut mem);
    assert_eq!(regs.get(A), 7);
    assert_eq!(regs.get(B), 12);
    assert_eq!(mem.as_slice()[0x10], 100);

    // Running again: the CAS sees 105, not 12, and leaves memory alone.
    run(&block, &mut regs, &mut mem);
    assert_eq!(regs.get(B), 105);
    assert_eq!(mem.as_slice()[0x10], 105);
}
