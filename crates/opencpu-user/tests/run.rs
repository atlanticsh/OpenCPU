//! Runs real executables through `Process` and checks their output against
//! qemu-riscv64's (recorded by the `build.sh` scripts).

use opencpu_user::{Exit, Host, Process, Signal};

/// Collects stdout and stderr; no input, a fixed clock and fixed randomness.
#[derive(Default)]
struct TestHost {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Host for TestHost {
    fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        match fd {
            1 => self.stdout.extend_from_slice(data),
            2 => self.stderr.extend_from_slice(data),
            _ => return -9,
        }
        data.len() as i64
    }

    fn read(&mut self, _fd: i32, _buf: &mut [u8]) -> i64 {
        0
    }

    fn is_tty(&mut self, _fd: i32) -> bool {
        false
    }

    fn clock(&mut self, _clock_id: i32) -> Option<(i64, i64)> {
        Some((1_700_000_000, 0))
    }

    fn random(&mut self, buf: &mut [u8]) {
        buf.fill(0x5a);
    }
}

fn read(path: &str) -> Vec<u8> {
    let full = format!("{}/{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&full).unwrap_or_else(|e| panic!("{full}: {e}"))
}

fn run(elf: &[u8], argv: &[&[u8]]) -> (Exit, TestHost) {
    let mut host = TestHost::default();
    let mut process = Process::load(elf, argv, &[b"HOME=/"], [7; 16]).expect("load");
    let exit = process.run(&mut host).expect("interpreter error");
    (exit, host)
}

#[test]
fn argv_and_auxv() {
    let (exit, host) = run(
        &read("tests/programs/args.elf"),
        &[b"args", b"one", b"two words", b"three"],
    );
    assert_eq!(host.stdout, read("tests/programs/args.out"));
    let status = String::from_utf8(read("tests/programs/args.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

#[test]
fn hello_world_in_c_with_musl() {
    let (exit, host) = run(&read("tests/programs/hello.elf"), &[b"hello", b"a", b"b"]);
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/hello.out"))
    );
    assert_eq!(host.stderr, read("tests/programs/hello.err"));
    let status = String::from_utf8(read("tests/programs/hello.status")).unwrap();
    assert_eq!(exit, Exit::Code(status.trim().parse().unwrap()));
}

#[test]
fn illegal_instruction_kills_with_sigill() {
    let (exit, _) = run(&read("tests/programs/illegal.elf"), &[b"illegal"]);
    assert!(matches!(
        exit,
        Exit::Signal {
            signal: Signal::Ill,
            ..
        }
    ));
    assert_eq!(exit.status(), 132); // like qemu-riscv64 and a real kernel
}

/// The lifter's end-to-end programs, now through the full user-mode runtime.
#[test]
fn lifter_programs() {
    for name in ["fib", "factorial", "sort", "bits"] {
        let dir = "../opencpu-lift-riscv/tests/programs";
        let (exit, host) = run(&read(&format!("{dir}/{name}.elf")), &[name.as_bytes()]);
        assert_eq!(host.stdout, read(&format!("{dir}/{name}.out")), "{name}");
        let status = String::from_utf8(read(&format!("{dir}/{name}.status"))).unwrap();
        assert_eq!(exit.status().to_string(), status.trim(), "{name}");
    }
}

#[test]
fn rejects_non_executables() {
    use opencpu_user::LoadError;
    let err = |bytes: &[u8]| Process::load(bytes, &[], &[], [0; 16]).err();
    assert_eq!(err(b"hello"), Some(LoadError::NotElf));
    let mut x86 = read("tests/programs/args.elf");
    x86[18] = 62; // EM_X86_64
    assert_eq!(err(&x86), Some(LoadError::WrongArchitecture));
}
