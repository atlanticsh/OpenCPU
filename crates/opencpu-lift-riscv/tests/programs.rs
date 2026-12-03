//! End-to-end: real RV64I Linux executables, run block by block through the
//! lifter and the IR interpreter, with just enough of a Linux user-mode
//! runtime (`write`, `exit`) to see their output.
//!
//! The programs and their expected stdout and exit status are in
//! `tests/programs/`; `build.sh` regenerates them, using qemu-riscv64 as the
//! reference.

use std::collections::HashMap;

use opencpu_decode_riscv::Reg;
use opencpu_interp::{BlockExit, FlatMemory, Interpreter, Memory, RegFile};
use opencpu_ir::{Block, ExitReason};
use opencpu_lift_riscv::{DEFAULT_MAX_INSTS, REGS, lift_block, reg_id};

const MEM_BASE: u64 = 0x1_0000;
const MEM_SIZE: usize = 4 << 20;
const SYS_WRITE: u64 = 64;
const SYS_EXIT: u64 = 93;
const SYS_EXIT_GROUP: u64 = 94;

/// Loads the `PT_LOAD` segments of a little-endian ELF64 executable into
/// memory and returns its entry point.
fn load_elf(elf: &[u8], mem: &mut FlatMemory) -> u64 {
    let u16_at = |o: usize| u16::from_le_bytes(elf[o..o + 2].try_into().unwrap());
    let u32_at = |o: usize| u32::from_le_bytes(elf[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(elf[o..o + 8].try_into().unwrap());
    assert_eq!(
        &elf[..6],
        b"\x7fELF\x02\x01",
        "not a little-endian ELF64 file"
    );
    assert_eq!(u16_at(18), 243, "not a RISC-V executable");

    let (phoff, phentsize, phnum) = (u64_at(32) as usize, u16_at(54) as usize, u16_at(56));
    for i in 0..usize::from(phnum) {
        let ph = phoff + i * phentsize;
        if u32_at(ph) != 1 {
            continue; // not PT_LOAD
        }
        let (offset, vaddr, filesz) = (u64_at(ph + 8) as usize, u64_at(ph + 16), u64_at(ph + 32));
        // The rest of the segment (memsz > filesz) is already zero.
        mem.write(vaddr, &elf[offset..offset + filesz as usize])
            .expect("segment outside the test memory");
    }
    u64_at(24)
}

struct Run {
    stdout: Vec<u8>,
    status: u64,
    blocks_executed: usize,
}

fn run_program(elf: &[u8]) -> Run {
    let mut mem = FlatMemory::new(MEM_BASE, MEM_SIZE);
    let mut pc = load_elf(elf, &mut mem);
    let mut regs = RegFile::new(&REGS);
    regs.set(reg_id(Reg::SP), u128::from(MEM_BASE + MEM_SIZE as u64 - 64));

    let mut cache: HashMap<u64, Block> = HashMap::new();
    let mut interp = Interpreter::new();
    let mut stdout = Vec::new();
    let x = |regs: &RegFile, r: Reg| regs.get(reg_id(r)) as u64;

    for blocks_executed in 0..10_000_000 {
        let block = cache
            .entry(pc)
            .or_insert_with(|| lift_block(pc, DEFAULT_MAX_INSTS, |a| mem.fetch_u16(a)));
        match interp.run(block, &mut regs, &mut mem).unwrap() {
            BlockExit::Jump(target) => pc = target,
            BlockExit::Exit {
                reason: ExitReason::Syscall,
                next_pc,
                ..
            } => {
                let ret = match x(&regs, Reg::A7) {
                    SYS_WRITE => {
                        let (buf, len) = (x(&regs, Reg::A1), x(&regs, Reg::A2) as usize);
                        let mut bytes = vec![0; len];
                        mem.read(buf, &mut bytes).expect("write from bad buffer");
                        assert_eq!(x(&regs, Reg::A0), 1, "only stdout is supported");
                        stdout.extend_from_slice(&bytes);
                        len as u64
                    }
                    SYS_EXIT | SYS_EXIT_GROUP => {
                        return Run {
                            stdout,
                            status: x(&regs, Reg::A0) & 0xff,
                            blocks_executed,
                        };
                    }
                    n => panic!("unsupported syscall {n}"),
                };
                regs.set(reg_id(Reg::A0), u128::from(ret));
                pc = next_pc;
            }
            other => panic!("program stopped at {pc:#x}: {other:?}"),
        }
    }
    panic!("program did not exit");
}

fn check(name: &str, elf: &[u8], out: &[u8], status: &str) {
    let run = run_program(elf);
    let words = |b: &[u8]| -> Vec<i64> {
        b.chunks(8)
            .map(|c| i64::from_le_bytes(c.try_into().unwrap()))
            .collect()
    };
    assert_eq!(
        words(&run.stdout),
        words(out),
        "{name}: stdout differs from qemu"
    );
    assert_eq!(run.status.to_string(), status.trim(), "{name}: exit status");
    assert!(run.blocks_executed > 0);
}

macro_rules! program_test {
    ($name:ident) => {
        #[test]
        fn $name() {
            let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs/");
            let name = stringify!($name);
            let read = |ext: &str| std::fs::read(format!("{dir}{name}.{ext}")).unwrap();
            let status = String::from_utf8(read("status")).unwrap();
            check(name, &read("elf"), &read("out"), &status);
        }
    };
}

program_test!(fib);
program_test!(factorial);
program_test!(sort);
program_test!(bits);

#[test]
fn fib_value() {
    // Independent of qemu: fib(90).
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs/");
    let run = run_program(&std::fs::read(format!("{dir}fib.elf")).unwrap());
    assert_eq!(run.stdout, 2_880_067_194_370_816_120u64.to_le_bytes());
}
