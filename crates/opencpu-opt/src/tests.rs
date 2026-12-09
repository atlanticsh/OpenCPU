//! Optimized blocks must behave exactly like the blocks they come from.
//! Random RISC-V code (loads and stores that often fault, floating point,
//! CSRs, compressed instructions) is lifted, then run raw and optimized
//! from the same random state.

extern crate std;

use alloc::vec::Vec;

use opencpu_interp::{FlatMemory, Interpreter, Memory, RegFile};
use opencpu_ir::{Block, Op, Terminator};
use opencpu_lift_riscv::{REGS, lift_block};

use crate::optimize;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

const BASE: u64 = 0x10000;
const SIZE: usize = 0x4000;
const CODE: u64 = 0x80_0000;

/// A random instruction of a major opcode that is mostly valid.
fn instruction(rng: &mut Rng) -> Vec<u8> {
    let r = rng.next();
    if r.is_multiple_of(4) {
        // Compressed (quadrants 0-2).
        let h = (r >> 8) as u16;
        let h = if h & 3 == 3 { h & !1 } else { h };
        return h.to_le_bytes().to_vec();
    }
    const MAJOR: [u32; 18] = [
        0x03, 0x13, 0x17, 0x1b, 0x23, 0x2f, 0x33, 0x37, 0x3b, 0x07, 0x27, 0x43, 0x47, 0x4b, 0x4f,
        0x53, 0x53, 0x73,
    ];
    let op = MAJOR[(r >> 8) as usize % MAJOR.len()];
    let word = ((r >> 32) as u32 & !0x7f) | op;
    word.to_le_bytes().to_vec()
}

fn random_block(rng: &mut Rng) -> Block {
    let mut code = Vec::new();
    for _ in 0..(1 + rng.next() % 24) {
        code.extend(instruction(rng));
    }
    lift_block(CODE, 64, |a| {
        let i = a.checked_sub(CODE)? as usize;
        Some(u16::from_le_bytes([*code.get(i)?, *code.get(i + 1)?]))
    })
}

fn random_state(rng: &mut Rng) -> (RegFile, FlatMemory) {
    let mut regs = RegFile::new(&REGS);
    for i in 0..REGS.len() as u16 {
        let r = rng.next();
        // Half the registers point into memory, so that accesses succeed.
        let value = if r.is_multiple_of(2) {
            BASE + (r >> 8) % SIZE as u64
        } else {
            rng.next()
        };
        regs.set(opencpu_ir::RegId(i), u128::from(value));
    }
    let mut mem = FlatMemory::new(BASE, SIZE);
    let bytes: Vec<u8> = (0..SIZE).map(|_| rng.next() as u8).collect();
    mem.write(BASE, &bytes).unwrap();
    (regs, mem)
}

fn ops(block: &Block) -> usize {
    block.insts.iter().map(|i| i.stmts.len()).sum()
}

#[test]
fn optimized_blocks_behave_like_the_originals() {
    let cases = std::env::var("OPENCPU_OPT_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(20_000);
    let mut rng = Rng(0x0123_4567_89ab_cdef);
    let (mut before, mut after) = (0, 0);
    for case in 0..cases {
        let raw = random_block(&mut rng);
        let mut opt = raw.clone();
        optimize(&mut opt);
        if let Err(e) = opt.validate() {
            panic!("case {case}: invalid optimized block: {e:?}\n{raw}\n{opt}");
        }
        assert_eq!(raw.insts.len(), opt.insts.len());
        before += ops(&raw);
        after += ops(&opt);

        let (regs, mem) = random_state(&mut rng);
        let (mut r1, mut m1) = (regs.clone(), mem.clone());
        let (mut r2, mut m2) = (regs, mem);
        let e1 = Interpreter::new().run(&raw, &mut r1, &mut m1);
        let e2 = Interpreter::new().run(&opt, &mut r2, &mut m2);
        if e1 != e2 || r1 != r2 || m1 != m2 {
            panic!("case {case}: optimized block differs\nexit {e1:?} vs {e2:?}\n{raw}\n{opt}");
        }
    }
    // The optimizer must also be worth something on this code.
    assert!(after < before, "{after} operations after, {before} before");
}

#[test]
fn the_hash_loop_shrinks() {
    // The hash loop of the CPU benchmark (cpu.c), as clang compiled it:
    // slli a4,a0,32; c.srli a4,32; xor a4,a4,s2; mul a4,a4,a2;
    // srli a5,a4,51; c.slli a4,13; c.addi a1,-1; or s2,a4,a5;
    // c.add a0,a3; c.bnez a1,.-0x1c
    let parcels: [u16; 15] = [
        0x1713, 0x0205, 0x9301, 0x4733, 0x0127, 0x0733, 0x02c7, 0x5793, 0x0337, 0x0736, 0x15fd,
        0x6933, 0x00f7, 0x9536, 0xf1f5,
    ];
    let code: Vec<u8> = parcels.iter().flat_map(|w| w.to_le_bytes()).collect();
    let mut block = lift_block(CODE, 64, |a| {
        let i = a.checked_sub(CODE)? as usize;
        Some(u16::from_le_bytes([*code.get(i)?, *code.get(i + 1)?]))
    });
    let before = ops(&block);
    optimize(&mut block);
    block.validate().unwrap();
    let writes = block
        .stmts()
        .filter(|s| matches!(s.op, Op::WriteReg { .. }))
        .count();
    // a4, a5, a1, s2 and a0, each written once.
    assert_eq!(writes, 5, "{block}");
    assert!(
        ops(&block) < before * 3 / 4,
        "{before} → {}\n{block}",
        ops(&block)
    );
    assert!(matches!(block.terminator, Terminator::Branch { .. }));
}
