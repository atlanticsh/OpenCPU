//! The official riscv-tests ISA suites (rv64ui, rv64um, rv64ua, rv64uf, rv64ud,
//! rv64uc), built for Linux user
//! mode by `tests/riscv-tests/build.sh` and run through the lifter and the IR
//! interpreter. Each test exits with status 0 on success, or with the number
//! of the failing test case.

mod common;

use common::run_program;

#[test]
fn official_riscv_tests() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/riscv-tests");
    let mut elfs: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "elf"))
        .collect();
    elfs.sort();
    assert!(elfs.len() >= 111, "riscv-tests not built: {}", elfs.len());

    let mut failures = Vec::new();
    for path in &elfs {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let elf = std::fs::read(path).unwrap();
        match std::panic::catch_unwind(|| run_program(&elf)) {
            Ok(run) if run.status == 0 => {}
            Ok(run) => failures.push(format!("{name}: test case {} failed", run.status)),
            Err(_) => failures.push(format!("{name}: stopped (see panic above)")),
        }
    }
    eprintln!("{} riscv-tests, {} failed", elfs.len(), failures.len());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
