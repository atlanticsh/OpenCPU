//! Runs real executables through `Process` and checks their output against
//! qemu-riscv64's (recorded by the `build.sh` scripts).

use std::collections::VecDeque;

use opencpu_user::{Exit, Fs, Host, Process, ROOT, Signal, StepStatus, WOULD_BLOCK};

/// Collects stdout and stderr, with a fixed clock and fixed randomness.
/// As a terminal (`tty`), it hands out queued keystrokes and reports
/// `WOULD_BLOCK` when there are none, like a browser does; otherwise stdin
/// is empty.
#[derive(Default)]
struct TestHost {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    tty: bool,
    input: VecDeque<u8>,
    /// Monotonic clock: advances 1 ms per reading, so sleeps end.
    ticks: i64,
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

    fn read(&mut self, _fd: i32, buf: &mut [u8]) -> i64 {
        if !self.tty {
            return 0;
        }
        if self.input.is_empty() {
            return WOULD_BLOCK;
        }
        let n = buf.len().min(self.input.len());
        for (dst, src) in buf.iter_mut().zip(self.input.drain(..n)) {
            *dst = src;
        }
        n as i64
    }

    fn is_tty(&mut self, _fd: i32) -> bool {
        self.tty
    }

    fn window_size(&mut self) -> (u16, u16) {
        (30, 100)
    }

    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)> {
        if clock_id == 1 {
            self.ticks += 1;
            return Some((self.ticks / 1000, self.ticks % 1000 * 1_000_000));
        }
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

/// Runs until the process waits for input or exits.
fn step_until_blocked(process: &mut Process, host: &mut TestHost) -> StepStatus {
    loop {
        match process.step(host, 10_000).expect("interpreter error") {
            StepStatus::Running => continue,
            status => return status,
        }
    }
}

#[test]
fn interactive_terminal_program() {
    let mut host = TestHost {
        tty: true,
        ..TestHost::default()
    };
    let elf = read("tests/programs/interact.elf");
    let mut process = Process::load(&elf, &[b"interact"], &[], [7; 16]).unwrap();

    // Waits at the prompt until there is input.
    assert_eq!(
        step_until_blocked(&mut process, &mut host),
        StepStatus::Blocked
    );
    assert_eq!(host.stdout, b"terminal 100x30\r\nname? ");

    // A typo fixed with Backspace, then Enter.
    host.input.extend(b"Ana\x7fn\r");
    assert_eq!(
        step_until_blocked(&mut process, &mut host),
        StepStatus::Blocked
    );
    // Raw mode: keys arrive one by one, without echo.
    host.input.extend(b"ab");
    assert_eq!(
        step_until_blocked(&mut process, &mut host),
        StepStatus::Blocked
    );
    host.input.extend(b"q");
    assert_eq!(
        step_until_blocked(&mut process, &mut host),
        StepStatus::Exited(Exit::Code(0))
    );

    let expected = "terminal 100x30\r\nname? Ana\x08 \x08n\r\nhello, Ann!\r\n\
                    press keys, q to quit\r\nkey 97\r\nkey 98\r\nbye\r\n";
    assert_eq!(String::from_utf8_lossy(&host.stdout), expected);
}

#[test]
fn ctrl_c_interrupts_a_read() {
    let mut host = TestHost {
        tty: true,
        ..TestHost::default()
    };
    let elf = read("tests/programs/interact.elf");
    let mut process = Process::load(&elf, &[b"interact"], &[], [7; 16]).unwrap();
    step_until_blocked(&mut process, &mut host);
    host.input.extend(b"An\x03");
    let status = step_until_blocked(&mut process, &mut host);
    let StepStatus::Exited(exit) = status else {
        panic!("{status:?}");
    };
    assert!(matches!(
        exit,
        Exit::Signal {
            signal: Signal::Int,
            ..
        }
    ));
    assert_eq!(exit.status(), 130);
    assert!(host.stdout.ends_with(b"name? An^C\r\n"));
}

#[test]
fn piped_stdin_is_not_a_terminal() {
    // No terminal: no echo, no line discipline, and stdin is empty.
    let (exit, host) = run(&read("tests/programs/interact.elf"), &[b"interact"]);
    assert_eq!(exit, Exit::Code(1));
    assert_eq!(host.stdout, b"name? \nno input\n");
}

#[test]
fn file_system_matches_linux() {
    // fstest works in its current directory; under qemu it ran in an empty
    // temporary directory, here it runs in /tmp.
    let fs = Fs::new();
    let tmp = fs.lookup(ROOT, b"/tmp", true).unwrap();
    let elf = read("tests/programs/fstest.elf");
    let mut process = Process::load_with_fs(fs, tmp, &elf, &[b"fstest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/fstest.out"))
    );
    let status = String::from_utf8(read("tests/programs/fstest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
    // It cleaned up after itself.
    assert!(process.fs().list(tmp).unwrap().is_empty());
}

#[test]
fn memory_matches_linux() {
    let elf = read("tests/programs/memtest.elf");
    let mut process = Process::load(&elf, &[b"memtest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/memtest.out"))
    );
    let status = String::from_utf8(read("tests/programs/memtest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

#[test]
fn threads_match_linux() {
    let elf = read("tests/programs/threadtest.elf");
    let mut process = Process::load(&elf, &[b"threadtest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/threadtest.out"))
    );
    let status = String::from_utf8(read("tests/programs/threadtest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

#[test]
fn events_and_timers_match_linux() {
    let elf = read("tests/programs/evtest.elf");
    let mut process = Process::load(&elf, &[b"evtest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/evtest.out"))
    );
    let status = String::from_utf8(read("tests/programs/evtest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

#[test]
fn signals_match_linux() {
    let elf = read("tests/programs/sigtest.elf");
    let mut process = Process::load(&elf, &[b"sigtest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/sigtest.out"))
    );
    let status = String::from_utf8(read("tests/programs/sigtest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

#[test]
fn processes_pipes_and_signals_match_linux() {
    // proctest runs itself with execve, by the path in argv[0].
    let elf = read("tests/programs/proctest.elf");
    let mut fs = Fs::new();
    fs.write_file(b"/bin/proctest", &elf, 0o755).unwrap();
    let mut process =
        Process::load_with_fs(fs, ROOT, &elf, &[b"/bin/proctest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/proctest.out"))
    );
    let status = String::from_utf8(read("tests/programs/proctest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
    // Every child was reaped.
    assert_eq!(process.process_count(), 1);
}
