extern crate std;

use std::string::ToString;
use std::vec::Vec;

use opencpu_ir::{Terminator, TrapKind};

use crate::*;

/// Fetches from a little code buffer at `base`.
fn code(base: u64, words: &[u32]) -> impl FnMut(u64) -> Option<u16> + '_ {
    move |addr| {
        let off = usize::try_from(addr.checked_sub(base)?).ok()?;
        let word = words.get(off / 4)?;
        Some(if off % 4 == 0 {
            *word as u16
        } else {
            (*word >> 16) as u16
        })
    }
}

#[test]
fn lifts_a_loop_body() {
    // 0x1000: addi a0, a0, -1
    // 0x1004: lw   t0, 8(sp)
    // 0x1008: bne  a0, zero, -8
    let words = [0xfff5_0513, 0x0081_2283, 0xfe05_1ce3];
    let block = lift_block(0x1000, DEFAULT_MAX_INSTS, code(0x1000, &words));
    let expected = "\
block 0x1000 {
  0x1000 (4):
    v0 = read_reg.i64 a0
    v1 = const.i64 0xffffffffffffffff
    v2 = add v0, v1
    write_reg a0, v2
  0x1004 (4):
    v3 = read_reg.i64 sp
    v4 = const.i64 0x8
    v5 = add v3, v4
    v6 = load.i32 v5 le
    v7 = sext.i64 v6
    write_reg t0, v7
  0x1008 (4):
    v8 = read_reg.i64 a0
    v9 = const.i64 0x0
    v10 = cmp ne v8, v9
  branch v10, 0x1000, 0x100c
}";
    assert_eq!(block.to_string(), expected);
    assert_eq!(block.validate(), Ok(()));
}

#[test]
fn x0_is_never_read_or_written() {
    // add zero, a0, a1 (no effect); sub a0, zero, a1; lw zero, 0(a0) (still loads)
    let words = [0x00b5_0033, 0x40b0_0533, 0x0005_2003, 0x0000_0073];
    let block = lift_block(0, DEFAULT_MAX_INSTS, code(0, &words));
    let text = block.to_string();
    assert!(!text.contains("zero"), "{text}");
    assert!(text.contains("load.i32"), "{text}");
    assert_eq!(block.insts[0].stmts.len(), 0);
}

#[test]
fn block_ends_at_limit_and_before_bad_instructions() {
    let nops = [0x0000_0013; 8];
    let block = lift_block(0, 3, code(0, &nops));
    assert_eq!(block.insts.len(), 3);
    assert_eq!(
        block.terminator,
        Terminator::Jump {
            target: 12,
            hint: JumpHint::None
        }
    );

    // nop; an illegal word (OP with funct7 0000010): the block stops before it…
    let words = [0x0000_0013, 0x04b5_0533];
    let block = lift_block(0, DEFAULT_MAX_INSTS, code(0, &words));
    assert_eq!(block.insts.len(), 1);
    assert!(matches!(
        block.terminator,
        Terminator::Jump { target: 4, .. }
    ));
    // …and the next block is the trap.
    let block = lift_block(4, DEFAULT_MAX_INSTS, code(0, &words));
    assert_eq!(
        block.terminator,
        Terminator::Trap {
            kind: TrapKind::IllegalInstruction,
            pc: 4
        }
    );

    // Running off the end of the code: fetch fault.
    let block = lift_block(8, DEFAULT_MAX_INSTS, code(0, &words));
    assert_eq!(
        block.terminator,
        Terminator::Trap {
            kind: TrapKind::FetchFault,
            pc: 8
        }
    );
}

#[test]
fn jump_hints() {
    let hint = |word: u32| match lift_block(0, 1, code(0, &[word])).terminator {
        Terminator::Jump { hint, .. } | Terminator::JumpIndirect { hint, .. } => hint,
        t => panic!("{t:?}"),
    };
    assert_eq!(hint(0x0080_00ef), JumpHint::Call); // jal ra, 8
    assert_eq!(hint(0x0080_006f), JumpHint::None); // jal zero, 8
    assert_eq!(hint(0x0000_8067), JumpHint::Return); // jalr zero, 0(ra)
    assert_eq!(hint(0x0005_00e7), JumpHint::Call); // jalr ra, 0(a0)
    assert_eq!(hint(0x0005_0067), JumpHint::None); // jalr zero, 0(a0)
}

#[test]
fn fences() {
    let kinds = |word: u32| -> Vec<std::string::String> {
        lift_block(0, 1, code(0, &[word])).insts[0]
            .stmts
            .iter()
            .map(|s| std::format!("{:?}", s.op))
            .collect()
    };
    assert_eq!(kinds(0x0ff0_000f), ["Fence(SeqCst)"]); // fence iorw, iorw
    assert_eq!(kinds(0x0230_000f), ["Fence(Acquire)"]); // fence r, rw
    assert_eq!(kinds(0x0310_000f), ["Fence(Release)"]); // fence rw, w
    assert_eq!(kinds(0x8330_000f), ["Fence(AcqRel)"]); // fence.tso
    assert!(kinds(0x0100_000f).is_empty()); // pause (fence w, 0)
}
