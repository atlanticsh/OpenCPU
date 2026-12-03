//! End-to-end: real RV64I Linux executables, run block by block through the
//! lifter and the IR interpreter, with just enough of a Linux user-mode
//! runtime (`write`, `exit`) to see their output.
//!
//! The programs and their expected stdout and exit status are in
//! `tests/programs/`; `build.sh` regenerates them, using qemu-riscv64 as the
//! reference.

mod common;

use common::run_program;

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
program_test!(fpdiff);

#[test]
fn fib_value() {
    // Independent of qemu: fib(90).
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs/");
    let run = run_program(&std::fs::read(format!("{dir}fib.elf")).unwrap());
    assert_eq!(run.stdout, 2_880_067_194_370_816_120u64.to_le_bytes());
}
