//! Differential test: lifter + IR interpreter against an independent RV64I
//! reference model written directly in Rust.
//!
//! Each case takes a random valid instruction (32-bit or compressed), random register values and a
//! small memory, runs one instruction both ways, and compares the registers,
//! the memory and how execution continues (next pc, exit, fault).

use opencpu_decode_riscv::{
    AmoOp, AmoWidth, BranchOp, Inst, LoadOp, Op32Op, OpImm32Op, OpImmOp, OpOp, Reg, StoreOp,
    decode_compressed, decode_word,
};
use opencpu_interp::{BlockExit, FlatMemory, Interpreter, Memory, RegFile};
use opencpu_ir::{ExitReason, RegId, TrapKind};
use opencpu_lift_riscv::{REGS, lift_block};

const CODE: u64 = 0x1_0000;
const DATA: u64 = 0x8_0000;
const DATA_SIZE: usize = 256;

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Next(u64),
    Exit(ExitReason),
    Fault { addr: u64, write: bool },
    Trap(TrapKind),
}

/// The reference's LR/SC reservation: address and the value `lr` read.
type Reservation = Option<(u64, u64)>;

/// The reference: RV64I semantics straight from the specification.
/// A 32-bit value sign-extended to 64 bits (both operands of `.w` atomics
/// compare this way, so unsigned min/max of sign-extended values matches the
/// 32-bit unsigned order).
fn sext_width(v: u64, width: AmoWidth) -> u64 {
    match width {
        AmoWidth::W => v as u32 as i32 as i64 as u64,
        AmoWidth::D => v,
    }
}

fn reference(
    inst: Inst,
    pc: u64,
    len: u64,
    x: &mut [u64; 32],
    mem: &mut FlatMemory,
    res: &mut Reservation,
) -> Outcome {
    let r = |x: &[u64; 32], reg: Reg| x[reg.index() as usize];
    let set = |x: &mut [u64; 32], reg: Reg, v: u64| {
        if !reg.is_zero() {
            x[reg.index() as usize] = v;
        }
    };
    let next = pc.wrapping_add(len);
    match inst {
        Inst::Lui { rd, imm } => set(x, rd, imm as i64 as u64),
        Inst::Auipc { rd, imm } => set(x, rd, pc.wrapping_add(imm as i64 as u64)),
        Inst::Jal { rd, offset } => {
            set(x, rd, next);
            return Outcome::Next(pc.wrapping_add(offset as i64 as u64));
        }
        Inst::Jalr { rd, rs1, offset } => {
            let target = r(x, rs1).wrapping_add(offset as i64 as u64) & !1;
            set(x, rd, next);
            return Outcome::Next(target);
        }
        Inst::Branch {
            op,
            rs1,
            rs2,
            offset,
        } => {
            let (a, b) = (r(x, rs1), r(x, rs2));
            let taken = match op {
                BranchOp::Beq => a == b,
                BranchOp::Bne => a != b,
                BranchOp::Blt => (a as i64) < (b as i64),
                BranchOp::Bge => (a as i64) >= (b as i64),
                BranchOp::Bltu => a < b,
                BranchOp::Bgeu => a >= b,
            };
            return Outcome::Next(if taken {
                pc.wrapping_add(offset as i64 as u64)
            } else {
                next
            });
        }
        Inst::Load {
            op,
            rd,
            rs1,
            offset,
        } => {
            let addr = r(x, rs1).wrapping_add(offset as i64 as u64);
            let mut buf = [0u8; 8];
            let size = op.size() as usize;
            if mem.read(addr, &mut buf[..size]).is_err() {
                return Outcome::Fault { addr, write: false };
            }
            let raw = u64::from_le_bytes(buf);
            let v = match op {
                LoadOp::Lb => raw as u8 as i8 as i64 as u64,
                LoadOp::Lh => raw as u16 as i16 as i64 as u64,
                LoadOp::Lw => raw as u32 as i32 as i64 as u64,
                LoadOp::Ld => raw,
                LoadOp::Lbu => raw as u8 as u64,
                LoadOp::Lhu => raw as u16 as u64,
                LoadOp::Lwu => raw as u32 as u64,
            };
            set(x, rd, v);
        }
        Inst::Store {
            op,
            rs1,
            rs2,
            offset,
        } => {
            let addr = r(x, rs1).wrapping_add(offset as i64 as u64);
            let size = match op {
                StoreOp::Sb => 1,
                StoreOp::Sh => 2,
                StoreOp::Sw => 4,
                StoreOp::Sd => 8,
            };
            if mem.write(addr, &r(x, rs2).to_le_bytes()[..size]).is_err() {
                return Outcome::Fault { addr, write: true };
            }
        }
        Inst::OpImm { op, rd, rs1, imm } => {
            let a = r(x, rs1);
            let i = imm as i64 as u64;
            let sh = imm as u32 & 63;
            let v = match op {
                OpImmOp::Addi => a.wrapping_add(i),
                OpImmOp::Slti => ((a as i64) < (i as i64)) as u64,
                OpImmOp::Sltiu => (a < i) as u64,
                OpImmOp::Xori => a ^ i,
                OpImmOp::Ori => a | i,
                OpImmOp::Andi => a & i,
                OpImmOp::Slli => a << sh,
                OpImmOp::Srli => a >> sh,
                OpImmOp::Srai => ((a as i64) >> sh) as u64,
            };
            set(x, rd, v);
        }
        Inst::Op { op, rd, rs1, rs2 } => {
            let (a, b) = (r(x, rs1), r(x, rs2));
            let sh = (b & 63) as u32;
            let v = match op {
                OpOp::Add => a.wrapping_add(b),
                OpOp::Sub => a.wrapping_sub(b),
                OpOp::Sll => a << sh,
                OpOp::Slt => ((a as i64) < (b as i64)) as u64,
                OpOp::Sltu => (a < b) as u64,
                OpOp::Xor => a ^ b,
                OpOp::Srl => a >> sh,
                OpOp::Sra => ((a as i64) >> sh) as u64,
                OpOp::Or => a | b,
                OpOp::And => a & b,
                OpOp::Mul => a.wrapping_mul(b),
                OpOp::Mulh => ((a as i64 as i128 * b as i64 as i128) >> 64) as u64,
                OpOp::Mulhsu => ((a as i64 as i128 * b as i128) >> 64) as u64,
                OpOp::Mulhu => ((a as u128 * b as u128) >> 64) as u64,
                OpOp::Div if b == 0 => u64::MAX,
                OpOp::Div => (a as i64).wrapping_div(b as i64) as u64,
                OpOp::Divu if b == 0 => u64::MAX,
                OpOp::Divu => a / b,
                OpOp::Rem if b == 0 => a,
                OpOp::Rem => (a as i64).wrapping_rem(b as i64) as u64,
                OpOp::Remu if b == 0 => a,
                OpOp::Remu => a % b,
            };
            set(x, rd, v);
        }
        Inst::OpImm32 { op, rd, rs1, imm } => {
            let a = r(x, rs1) as u32;
            let sh = imm as u32 & 31;
            let v = match op {
                OpImm32Op::Addiw => a.wrapping_add(imm as u32),
                OpImm32Op::Slliw => a << sh,
                OpImm32Op::Srliw => a >> sh,
                OpImm32Op::Sraiw => ((a as i32) >> sh) as u32,
            };
            set(x, rd, v as i32 as i64 as u64);
        }
        Inst::Op32 { op, rd, rs1, rs2 } => {
            let (a, b) = (r(x, rs1) as u32, r(x, rs2) as u32);
            let sh = b & 31;
            let v = match op {
                Op32Op::Addw => a.wrapping_add(b),
                Op32Op::Subw => a.wrapping_sub(b),
                Op32Op::Sllw => a << sh,
                Op32Op::Srlw => a >> sh,
                Op32Op::Sraw => ((a as i32) >> sh) as u32,
                Op32Op::Mulw => a.wrapping_mul(b),
                Op32Op::Divw if b == 0 => u32::MAX,
                Op32Op::Divw => (a as i32).wrapping_div(b as i32) as u32,
                Op32Op::Divuw if b == 0 => u32::MAX,
                Op32Op::Divuw => a / b,
                Op32Op::Remw if b == 0 => a,
                Op32Op::Remw => (a as i32).wrapping_rem(b as i32) as u32,
                Op32Op::Remuw if b == 0 => a,
                Op32Op::Remuw => a % b,
            };
            set(x, rd, v as i32 as i64 as u64);
        }
        Inst::Lr { width, rd, rs1, .. } => {
            let addr = r(x, rs1);
            let size = width.size() as usize;
            if addr % size as u64 != 0 {
                return Outcome::Trap(TrapKind::MisalignedAccess);
            }
            let mut buf = [0u8; 8];
            if mem.read(addr, &mut buf[..size]).is_err() {
                return Outcome::Fault { addr, write: false };
            }
            let v = sext_width(u64::from_le_bytes(buf), width);
            set(x, rd, v);
            *res = Some((addr, v));
        }
        Inst::Sc {
            width,
            rd,
            rs1,
            rs2,
            ..
        } => {
            let addr = r(x, rs1);
            let size = width.size() as usize;
            if addr % size as u64 != 0 {
                return Outcome::Trap(TrapKind::MisalignedAccess);
            }
            // Like the lifter, an SC always accesses memory, so it may fault
            // even without a reservation.
            let mut buf = [0u8; 8];
            if mem.read(addr, &mut buf[..size]).is_err() {
                return Outcome::Fault { addr, write: true };
            }
            let current = sext_width(u64::from_le_bytes(buf), width);
            let ok = matches!(*res, Some((a, v)) if a == addr && v == current);
            if ok {
                mem.write(addr, &r(x, rs2).to_le_bytes()[..size]).unwrap();
            }
            set(x, rd, u64::from(!ok));
            *res = None;
        }
        Inst::Amo {
            op,
            width,
            rd,
            rs1,
            rs2,
            ..
        } => {
            let addr = r(x, rs1);
            let size = width.size() as usize;
            if addr % size as u64 != 0 {
                return Outcome::Trap(TrapKind::MisalignedAccess);
            }
            let mut buf = [0u8; 8];
            if mem.read(addr, &mut buf[..size]).is_err() {
                return Outcome::Fault { addr, write: true };
            }
            let old = sext_width(u64::from_le_bytes(buf), width);
            let val = sext_width(r(x, rs2), width);
            let new = match op {
                AmoOp::Swap => val,
                AmoOp::Add => old.wrapping_add(val),
                AmoOp::Xor => old ^ val,
                AmoOp::And => old & val,
                AmoOp::Or => old | val,
                AmoOp::Min => (old as i64).min(val as i64) as u64,
                AmoOp::Max => (old as i64).max(val as i64) as u64,
                AmoOp::Minu => old.min(val),
                AmoOp::Maxu => old.max(val),
            };
            mem.write(addr, &new.to_le_bytes()[..size]).unwrap();
            set(x, rd, old);
        }
        Inst::Fence { .. } | Inst::FenceTso => {}
        Inst::FenceI => return Outcome::Exit(ExitReason::SyncInstructionCache),
        Inst::Ecall => return Outcome::Exit(ExitReason::Syscall),
        Inst::Ebreak => return Outcome::Exit(ExitReason::Breakpoint),
        // Floating point and CSRs are checked against qemu by the fpdiff
        // program and the rv64uf/rv64ud suites instead.
        _ => unreachable!("filtered out before"),
    }
    Outcome::Next(next)
}

/// The system under test: lift one instruction and interpret it.
fn lifted(word: u32, len: u64, pc: u64, regs: &mut RegFile, mem: &mut FlatMemory) -> Outcome {
    let block = lift_block(pc, 1, |addr| match addr.wrapping_sub(pc) {
        0 => Some(word as u16),
        2 if len == 4 => Some((word >> 16) as u16),
        _ => None,
    });
    block.validate().expect("lifter produced an invalid block");
    // The optimized block must do exactly the same.
    let mut optimized = block.clone();
    opencpu_opt::optimize(&mut optimized);
    optimized
        .validate()
        .expect("optimizer produced an invalid block");
    let (mut r2, mut m2) = (regs.clone(), mem.clone());
    let exit = Interpreter::new().run(&block, regs, mem).unwrap();
    let exit2 = Interpreter::new()
        .run(&optimized, &mut r2, &mut m2)
        .unwrap();
    assert_eq!(
        (exit, &*regs, &*mem),
        (exit2, &r2, &m2),
        "optimized block differs"
    );
    match exit {
        BlockExit::Jump(target) => Outcome::Next(target),
        BlockExit::Exit {
            reason,
            pc: p,
            next_pc,
        } => {
            assert_eq!((p, next_pc), (pc, pc + len));
            Outcome::Exit(reason)
        }
        BlockExit::MemoryFault { pc: p, addr, write } => {
            assert_eq!(p, pc);
            Outcome::Fault { addr, write }
        }
        BlockExit::Trap { kind, pc: p } => {
            assert_eq!(p, pc);
            Outcome::Trap(kind)
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Register values biased toward edge cases.
    fn value(&mut self) -> u64 {
        match self.next() % 8 {
            0 => 0,
            1 => u64::MAX,
            2 => 1 << 63,
            3 => (1 << 63) - 1,
            4 => self.next() % 64,
            5 => 0xffff_ffff_8000_0000 | (self.next() & 0x7fff_ffff),
            _ => self.next(),
        }
    }
}

const OPCODES: [u32; 14] = [
    0x2f, 0x03, 0x0f, 0x13, 0x17, 0x1b, 0x23, 0x33, 0x37, 0x3b, 0x63, 0x67, 0x6f, 0x73,
];

#[test]
fn matches_reference_model() {
    let cases: usize = std::env::var("OPENCPU_DIFF_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200_000);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut checked = 0;
    let mut seen = std::collections::BTreeSet::new();
    let mut compressed = 0;

    while checked < cases {
        let r = rng.next();
        let fields = if r.is_multiple_of(3) {
            (r >> 32) as u32 & (rng.next() as u32)
        } else {
            (r >> 32) as u32
        };
        // A quarter of the cases are compressed (16-bit) instructions.
        let (word, len) = if r.is_multiple_of(4) {
            let half = (fields >> 16) as u16;
            if half & 0b11 == 0b11 {
                continue;
            }
            (u32::from(half), 2)
        } else {
            (
                (fields & !0x7f) | OPCODES[(r as usize >> 8) % OPCODES.len()],
                4,
            )
        };
        // fence.tso is a single encoding that random words rarely hit.
        let (word, len) = if checked == 0 {
            (0x8330_000f, 4)
        } else {
            (word, len)
        };
        let decoded = if len == 2 {
            decode_compressed(word as u16)
        } else {
            decode_word(word)
        };
        let Ok(inst) = decoded else {
            continue;
        };
        if is_float_or_csr(&inst) {
            continue;
        }

        let mut x = [0u64; 32];
        for v in x.iter_mut().skip(1) {
            *v = rng.value();
        }
        // Point most memory accesses into the data region (some stay random,
        // to exercise faults).
        if let Inst::Load { rs1, offset, .. } | Inst::Store { rs1, offset, .. } = inst
            && !rs1.is_zero()
            && !rng.next().is_multiple_of(8)
        {
            let target = DATA + rng.next() % (DATA_SIZE as u64 + 8);
            x[rs1.index() as usize] = target.wrapping_sub(offset as i64 as u64);
        }
        // Atomics: mostly aligned addresses in the data region.
        if let Inst::Lr { rs1, .. } | Inst::Sc { rs1, .. } | Inst::Amo { rs1, .. } = inst
            && !rs1.is_zero()
            && !rng.next().is_multiple_of(8)
        {
            let slot = rng.next() % (DATA_SIZE as u64 / 8 + 1);
            let skew = [0, 0, 0, 4, 2][rng.next() as usize % 5];
            x[rs1.index() as usize] = DATA + slot * 8 + skew;
        }
        let pc = CODE + (rng.next() % 2048) * 2;

        let mut mem_ref = FlatMemory::new(DATA, DATA_SIZE);
        for b in mem_ref.as_mut_slice() {
            *b = rng.next() as u8;
        }
        let mut mem_ir = mem_ref.clone();
        let mut regs = RegFile::new(&REGS);
        for (i, v) in x.iter().enumerate() {
            regs.set(RegId(i as u16), u128::from(*v));
        }

        let expected = reference(inst, pc, len, &mut x, &mut mem_ref, &mut None);
        let actual = lifted(word, len, pc, &mut regs, &mut mem_ir);

        let ctx = || format!("{word:#010x} `{inst}` at {pc:#x}");
        assert_eq!(actual, expected, "outcome of {}", ctx());
        for (i, v) in x.iter().enumerate() {
            assert_eq!(
                regs.get(RegId(i as u16)),
                u128::from(*v),
                "x{i} after {}",
                ctx()
            );
        }
        assert_eq!(mem_ir, mem_ref, "memory after {}", ctx());

        seen.insert(inst.mnemonic());
        compressed += usize::from(len == 2);
        checked += 1;
    }

    // Every RV64IMA + Zifencei mnemonic was exercised.
    assert_eq!(seen.len(), 89, "mnemonics seen: {seen:?}");
    assert!(compressed > cases / 8, "only {compressed} compressed cases");
}

fn is_float_or_csr(inst: &Inst) -> bool {
    matches!(
        inst,
        Inst::FLoad { .. }
            | Inst::FStore { .. }
            | Inst::FMulAdd { .. }
            | Inst::FArith { .. }
            | Inst::FSqrt { .. }
            | Inst::FSgnj { .. }
            | Inst::FMinMax { .. }
            | Inst::FCmp { .. }
            | Inst::FClass { .. }
            | Inst::FCvtToInt { .. }
            | Inst::FCvtFromInt { .. }
            | Inst::FCvtFmt { .. }
            | Inst::FMvToInt { .. }
            | Inst::FMvFromInt { .. }
            | Inst::Csr { .. }
    )
}
