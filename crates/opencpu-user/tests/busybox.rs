//! BusyBox applets on the in-memory file system, with expected output
//! recorded from qemu-riscv64.
//!
//! BusyBox is GPL-licensed and not part of the repository: run
//! `tests/busybox/fetch.sh DIR` and set `OPENCPU_BUSYBOX=DIR/busybox` to
//! enable this test. Without it, the test is skipped (or fails if
//! `OPENCPU_REQUIRE_BUSYBOX` is set).

use opencpu_user::{Exit, Fs, Host, NodeKind, Process, ROOT};

thread_local! {
    /// Whether processes made by this test thread run hot code compiled.
    static JIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `Process::load_with_fs`, with the JIT if the test asked for it
/// (compiling blocks after 2 runs).
fn load_with_fs(
    fs: Fs,
    cwd: opencpu_user::Ino,
    elf: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
) -> Result<Process, opencpu_user::LoadError> {
    #[allow(unused_mut)]
    let mut process = Process::load_with_fs(fs, cwd, elf, argv, envp, random)?;
    #[cfg(feature = "wasmtime")]
    if JIT.get() {
        process.set_jit(Box::new(opencpu_user::WasmtimeJit::new().unwrap()));
        process.set_jit_threshold(2);
    }
    Ok(process)
}

#[derive(Default)]
struct Output {
    stdout: Vec<u8>,
    /// Monotonic clock: advances 1 ms per reading, so sleeps end.
    ticks: i64,
}

impl Host for Output {
    fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        if fd == 1 || fd == 2 {
            self.stdout.extend_from_slice(data);
        }
        data.len() as i64
    }
    fn read(&mut self, _fd: i32, _buf: &mut [u8]) -> i64 {
        0
    }
    fn is_tty(&mut self, _fd: i32) -> bool {
        false
    }
    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)> {
        if clock_id == 1 {
            self.ticks += 1;
            return Some((self.ticks / 1000, self.ticks % 1000 * 1_000_000));
        }
        Some((1_700_000_000, 0))
    }
    fn random(&mut self, buf: &mut [u8]) {
        buf.fill(1);
    }
}

/// `/bin/busybox` and a `/work` directory with a few files.
fn image(busybox: &[u8]) -> Fs {
    let mut fs = Fs::new();
    fs.write_file(b"/bin/busybox", busybox, 0o755).unwrap();
    fs.write_file(b"/work/fruits", b"banana\napple\ncherry\napple\n", 0o644)
        .unwrap();
    fs.write_file(b"/work/text", b"hello world\nfoo bar baz\n", 0o644)
        .unwrap();
    fs.write_file(b"/work/sub/x", b"x\n", 0o644).unwrap();
    fs.write_file(
        b"/opt/script.sh",
        b"#!/bin/sh\necho script args: \"$@\"\nexit 3\n",
        0o755,
    )
    .unwrap();
    let bin = fs.lookup(ROOT, b"/bin", true).unwrap();
    for applet in [
        "sh", "ls", "grep", "cat", "sort", "head", "wc", "sleep", "false",
    ] {
        fs.create(
            bin,
            applet.as_bytes(),
            NodeKind::Symlink(b"busybox".to_vec()),
            0o777,
        )
        .unwrap();
    }
    let work = fs.lookup(ROOT, b"/work", true).unwrap();
    fs.create(work, b"link", NodeKind::Symlink(b"text".to_vec()), 0o777)
        .unwrap();
    fs
}

fn run(busybox: &[u8], args: &[&str]) -> (Exit, String) {
    let fs = image(busybox);
    let work = fs.lookup(ROOT, b"/work", true).unwrap();
    let argv: Vec<&[u8]> = std::iter::once(&b"busybox"[..])
        .chain(args.iter().map(|a| a.as_bytes()))
        .collect();
    let mut process = load_with_fs(fs, work, busybox, &argv, &[b"PATH=/bin"], [3; 16]).unwrap();
    let mut out = Output::default();
    let exit = process.run(&mut out).unwrap();
    (exit, String::from_utf8_lossy(&out.stdout).into_owned())
}

fn busybox() -> Option<Vec<u8>> {
    let Some(path) = std::env::var_os("OPENCPU_BUSYBOX") else {
        assert!(
            std::env::var_os("OPENCPU_REQUIRE_BUSYBOX").is_none(),
            "OPENCPU_BUSYBOX is not set"
        );
        eprintln!("skipping: set OPENCPU_BUSYBOX to a RISC-V busybox (tests/busybox/fetch.sh)");
        return None;
    };
    Some(std::fs::read(path).expect("read busybox"))
}

#[test]
fn busybox_shell_matches_linux() {
    busybox_shell_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn busybox_shell_matches_linux_jit() {
    JIT.set(true);
    busybox_shell_matches_linux_body();
}

fn busybox_shell_matches_linux_body() {
    let Some(busybox) = busybox() else { return };
    // Pipelines, a #! script, command substitution, signals and traps:
    // fork, execve, pipes, wait4, kill and handlers.
    let script = "echo hi; ls | grep i; echo st=$?; cat fruits | sort | head -2; \
                  /opt/script.sh a b; echo rc=$?; x=$(echo sub); echo $x; false || echo ok; \
                  sh -c 'kill -TERM $$'; echo killed=$?; \
                  trap 'echo got INT' INT; kill -INT $$; echo after; \
                  for i in 1 2 3; do echo $i; done | wc -l; sleep 0.1; echo slept";
    let (exit, output) = run(&busybox, &["sh", "-c", script]);
    assert_eq!(exit, Exit::Code(0), "{output}");
    // Recorded from qemu-riscv64 (where "Terminated" comes from the shell).
    assert_eq!(
        output,
        "hi\nfruits\nlink\nst=0\napple\napple\nscript args: a b\nrc=3\nsub\nok\n\
         Terminated\nkilled=143\ngot INT\nafter\n3\nslept\n"
    );
}

#[test]
fn busybox_applets_match_linux() {
    busybox_applets_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn busybox_applets_match_linux_jit() {
    JIT.set(true);
    busybox_applets_match_linux_body();
}

fn busybox_applets_match_linux_body() {
    let Some(path) = std::env::var_os("OPENCPU_BUSYBOX") else {
        assert!(
            std::env::var_os("OPENCPU_REQUIRE_BUSYBOX").is_none(),
            "OPENCPU_BUSYBOX is not set"
        );
        eprintln!("skipping: set OPENCPU_BUSYBOX to a RISC-V busybox (tests/busybox/fetch.sh)");
        return;
    };
    let busybox = std::fs::read(path).expect("read busybox");

    let cases: &[(&[&str], &str)] = &[
        (
            &["cat", "-n", "text"],
            "     1\thello world\n     2\tfoo bar baz\n",
        ),
        (
            &["wc", "fruits", "text"],
            "        4         4        26 fruits\n        2         5        24 text\n        6         9        50 total\n",
        ),
        (
            &["uniq", "-c", "fruits"],
            "      1 banana\n      1 apple\n      1 cherry\n      1 apple\n",
        ),
        (
            &["md5sum", "fruits"],
            "763c338aa6f038f8ef266c493c28b213  fruits\n",
        ),
        (
            &["sha256sum", "text"],
            "6ece7641241abdb8f6b02345540cd5e62c15bfdcb113d42930983525bfb35646  text\n",
        ),
        (&["grep", "-n", "apple", "fruits"], "2:apple\n4:apple\n"),
        (
            &["sed", "s/apple/APPLE/", "fruits"],
            "banana\nAPPLE\ncherry\nAPPLE\n",
        ),
        (&["ls", "-R"], ".:\nfruits\nlink\nsub\ntext\n\n./sub:\nx\n"),
        (
            &["stat", "-c", "%n:%s:%a:%F", "fruits", "sub", "link"],
            "fruits:26:644:regular file\nsub:60:755:directory\nlink:4:777:symbolic link\n",
        ),
        (&["head", "-c", "5", "text"], "hello"),
        (&["od", "-An", "-tx1", "sub/x"], " 78 0a\n"),
        // Floating point.
        (&["sort", "fruits"], "apple\napple\nbanana\ncherry\n"),
        (&["seq", "1", "0.5", "3"], "1.0\n1.5\n2.0\n2.5\n3.0\n"),
        (
            &["awk", "{print NR, length($0) * 1.5}", "text"],
            "1 16.5\n2 16.5\n",
        ),
        (&["printf", "%.4e\\n", "12345.678"], "1.2346e+04\n"),
        (&["test", "-f", "fruits"], ""),
    ];
    for (args, expected) in cases {
        let (exit, output) = run(&busybox, args);
        assert_eq!(exit, Exit::Code(0), "{args:?}: {output}");
        assert_eq!(output, *expected, "{args:?}");
    }

    let (exit, output) = run(&busybox, &["cat", "missing"]);
    assert_eq!(exit, Exit::Code(1));
    assert_eq!(
        output,
        "cat: can't open 'missing': No such file or directory\n"
    );
}

/// A terminal that hands out queued keystrokes and reports `WOULD_BLOCK`
/// when there are none, like a browser.
#[derive(Default)]
struct Terminal {
    screen: Vec<u8>,
    keys: std::collections::VecDeque<u8>,
    ticks: i64,
}

impl Host for Terminal {
    fn write(&mut self, _fd: i32, data: &[u8]) -> i64 {
        self.screen.extend_from_slice(data);
        data.len() as i64
    }
    fn read(&mut self, _fd: i32, buf: &mut [u8]) -> i64 {
        if self.keys.is_empty() {
            return opencpu_user::WOULD_BLOCK;
        }
        let n = buf.len().min(self.keys.len());
        for (dst, src) in buf.iter_mut().zip(self.keys.drain(..n)) {
            *dst = src;
        }
        n as i64
    }
    fn is_tty(&mut self, _fd: i32) -> bool {
        true
    }
    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)> {
        if clock_id == 1 {
            self.ticks += 1;
            return Some((self.ticks / 1000, self.ticks % 1000 * 1_000_000));
        }
        Some((1_700_000_000, 0))
    }
    fn random(&mut self, buf: &mut [u8]) {
        buf.fill(1);
    }
}

#[test]
fn interactive_shell_survives_ctrl_c() {
    interactive_shell_survives_ctrl_c_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn interactive_shell_survives_ctrl_c_jit() {
    JIT.set(true);
    interactive_shell_survives_ctrl_c_body();
}

fn interactive_shell_survives_ctrl_c_body() {
    use opencpu_user::StepStatus;
    let Some(busybox) = busybox() else { return };
    let fs = image(&busybox);
    let work = fs.lookup(ROOT, b"/work", true).unwrap();
    let mut process = load_with_fs(
        fs,
        work,
        &busybox,
        &[b"sh"],
        &[b"PATH=/bin", b"PS1=$ "],
        [3; 16],
    )
    .unwrap();
    let mut term = Terminal::default();
    let settle = |process: &mut Process, term: &mut Terminal, keys: &[u8]| {
        term.keys.extend(keys);
        // Until everyone waits for the keyboard (a sleeping child counts as
        // running: its clock advances as the shell polls).
        for _ in 0..200 {
            match process.step(term, 10_000).unwrap() {
                StepStatus::Exited(exit) => return Some(exit),
                StepStatus::Blocked
                    if term.keys.is_empty() && process.timer_deadline().is_none() =>
                {
                    return None;
                }
                _ => {}
            }
        }
        None
    };
    settle(&mut process, &mut term, b"");
    settle(&mut process, &mut term, b"echo hi | cat\r");
    // A long sleep, interrupted by Ctrl-C: only the child dies.
    settle(&mut process, &mut term, b"sleep 50; echo NOT\r");
    assert_eq!(
        process.process_count(),
        2,
        "sleep is running: {:?}",
        String::from_utf8_lossy(&term.screen)
    );
    settle(&mut process, &mut term, b"\x03");
    settle(&mut process, &mut term, b"echo alive $?\r");
    let exit = settle(&mut process, &mut term, b"exit 7\r");
    assert_eq!(exit, Some(Exit::Code(7)));
    let screen = String::from_utf8_lossy(&term.screen).replace("\x1b[6n", "");
    assert!(screen.contains("$ echo hi | cat\r\nhi\r\n"), "{screen:?}");
    assert!(screen.contains("$ sleep 50; echo NOT\r\n^C"), "{screen:?}");
    assert!(!screen.contains("\nNOT\r\n"), "{screen:?}");
    assert!(screen.contains("alive 130\r\n"), "{screen:?}");
}

#[test]
fn busybox_serves_an_inbound_connection() {
    busybox_serves_an_inbound_connection_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn busybox_serves_an_inbound_connection_jit() {
    JIT.set(true);
    busybox_serves_an_inbound_connection_body();
}

/// `nc -l` in the guest takes a connection from outside (as a published
/// port or a browser tab would open), with what qemu shows for the same
/// exchange: the client's line on nc's stdout, the file's line back.
fn busybox_serves_an_inbound_connection_body() {
    use opencpu_user::StepStatus;
    let Some(busybox) = busybox() else { return };
    let mut fs = image(&busybox);
    fs.write_file(b"/work/reply.txt", b"hello from the guest\n", 0o644)
        .unwrap();
    let work = fs.lookup(ROOT, b"/work", true).unwrap();
    let argv: [&[u8]; 3] = [b"sh", b"-c", b"busybox nc -l -p 8080 < reply.txt"];
    let mut process = load_with_fs(fs, work, &busybox, &argv, &[b"PATH=/bin"], [3; 16]).unwrap();
    let mut out = Output::default();

    assert_eq!(process.inbound_connect(8080), Err(-111));
    for _ in 0..1000 {
        if process.listening_ports() == [8080] {
            break;
        }
        process.step(&mut out, 10_000).unwrap();
    }
    assert_eq!(process.listening_ports(), [8080]);

    let conn = process.inbound_connect(8080).unwrap();
    assert_eq!(process.inbound_write(conn, b"ping\n"), 5);
    process.inbound_shutdown(conn);
    let mut reply = Vec::new();
    let mut buf = [0u8; 256];
    let exit = loop {
        let status = process.step(&mut out, 10_000).unwrap();
        loop {
            let n = process.inbound_read(conn, &mut buf);
            if n <= 0 {
                break;
            }
            reply.extend_from_slice(&buf[..n as usize]);
        }
        if let StepStatus::Exited(exit) = status {
            break exit;
        }
    };
    assert_eq!(process.inbound_read(conn, &mut buf), 0);
    process.inbound_close(conn);
    assert_eq!(String::from_utf8_lossy(&reply), "hello from the guest\n");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ping\n");
    assert_eq!(exit.status(), 0);
}

// ---- Machines ------------------------------------------------------------

/// A machine over the BusyBox tree (with `stty` too), started programs
/// working in `/work`.
fn busybox_machine(busybox: &[u8]) -> Process {
    let mut fs = image(busybox);
    let bin = fs.lookup(ROOT, b"/bin", true).unwrap();
    fs.create(bin, b"stty", NodeKind::Symlink(b"busybox".to_vec()), 0o777)
        .unwrap();
    Process::boot(fs, &opencpu_user::BootOptions::default())
}

fn machine_spec(m: &Process, argv: &[&[u8]]) -> opencpu_user::SpawnSpec {
    let mut spec = m.spawn_spec(argv);
    spec.envp = vec![b"PATH=/bin".to_vec(), b"PS1=$ ".to_vec()];
    spec.cwd = b"/work".to_vec();
    spec
}

/// Steps until every program waits, reading `channel`. Sleeping programs
/// due within `max_wait_ms` are waited for (the clock jumps to their
/// deadline), as a host would; longer sleeps are left running.
fn machine_settle(m: &mut Process, out: &mut Output, channel: u32, max_wait_ms: i64) -> String {
    use opencpu_user::StepStatus;
    let mut text = Vec::new();
    for _ in 0..2000 {
        let status = m.step(out, 10_000).unwrap();
        while let Ok(Some(data)) = m.channel_read(channel, 4096) {
            if data.is_empty() {
                break;
            }
            text.extend_from_slice(&data);
        }
        if status == StepStatus::Blocked {
            match m.timer_deadline() {
                Some(deadline) if (deadline / 1_000_000) as i64 - out.ticks <= max_wait_ms => {
                    out.ticks = out.ticks.max((deadline / 1_000_000) as i64 + 1);
                }
                _ => break,
            }
        }
    }
    String::from_utf8_lossy(&text).replace("\x1b[6n", "")
}

#[test]
fn machine_cat_echoes_its_input() {
    let Some(busybox) = busybox() else { return };
    let mut m = busybox_machine(&busybox);
    let mut out = Output::default();
    let spec = machine_spec(&m, &[b"cat"]);
    let s = m.spawn(&mut out, &spec).unwrap();
    assert_eq!(m.channel_write(s.stdin, b"hello\n"), Ok(6));
    assert_eq!(
        machine_settle(&mut m, &mut out, s.stdout, i64::MAX),
        "hello\n"
    );
    m.channel_close(s.stdin).unwrap();
    machine_settle(&mut m, &mut out, s.stdout, i64::MAX);
    assert_eq!(m.take_exits()[0].exit, Exit::Code(0));
    assert_eq!(m.channel_read(s.stdout, 10), Ok(None));
}

#[test]
fn machine_shell_on_a_terminal() {
    use opencpu_user::{Activity, Stdio, WaitReason};
    let Some(busybox) = busybox() else { return };
    let mut m = busybox_machine(&busybox);
    let mut out = Output::default();
    let mut spec = machine_spec(&m, &[b"sh"]);
    spec.stdio = Stdio::Terminal { rows: 24, cols: 80 };
    let s = m.spawn(&mut out, &spec).unwrap();
    let ch = s.stdout;
    assert!(machine_settle(&mut m, &mut out, ch, i64::MAX).ends_with("$ "));
    m.channel_write(ch, b"echo hi\r").unwrap();
    let screen = machine_settle(&mut m, &mut out, ch, i64::MAX);
    assert!(screen.contains("echo hi\r\nhi\r\n"), "{screen:?}");
    m.channel_write(ch, b"stty size\r").unwrap();
    let screen = machine_settle(&mut m, &mut out, ch, i64::MAX);
    assert!(screen.contains("\r\n24 80\r\n"), "{screen:?}");
    m.channel_resize(ch, 30, 100).unwrap();
    m.channel_write(ch, b"stty size\r").unwrap();
    let screen = machine_settle(&mut m, &mut out, ch, i64::MAX);
    assert!(screen.contains("\r\n30 100\r\n"), "{screen:?}");
    // Ctrl-C interrupts a sleep; the shell lives on.
    m.channel_write(ch, b"sleep 50; echo NOT\r").unwrap();
    machine_settle(&mut m, &mut out, ch, 1000);
    assert!(matches!(
        m.activity(),
        Activity::Waiting {
            on: WaitReason::Timer,
            ..
        }
    ));
    m.channel_write(ch, b"\x03").unwrap();
    let screen = machine_settle(&mut m, &mut out, ch, i64::MAX);
    assert!(screen.contains("^C"), "{screen:?}");
    assert!(!screen.contains("NOT"), "{screen:?}");
    m.channel_write(ch, b"echo alive $?\r").unwrap();
    let screen = machine_settle(&mut m, &mut out, ch, i64::MAX);
    assert!(screen.contains("alive 130\r\n"), "{screen:?}");
    m.channel_write(ch, b"exit 7\r").unwrap();
    machine_settle(&mut m, &mut out, ch, i64::MAX);
    assert_eq!(m.take_exits()[0].exit, Exit::Code(7));
}

#[test]
fn machine_reports_what_a_shell_runs() {
    use opencpu_user::ProcEvent;
    let Some(busybox) = busybox() else { return };
    let mut m = busybox_machine(&busybox);
    let mut out = Output::default();
    m.set_proc_events(true);
    let spec = machine_spec(&m, &[b"sh", b"-c", b"ls; echo x"]);
    let s = m.spawn(&mut out, &spec).unwrap();
    let text = machine_settle(&mut m, &mut out, s.stdout, i64::MAX);
    assert!(text.ends_with("x\n"), "{text:?}");
    let events = m.take_proc_events();
    let execs: Vec<(u32, Vec<u8>)> = events
        .iter()
        .filter_map(|e| match e {
            ProcEvent::Exec { ppid, argv, .. } => Some((*ppid, argv[0].clone())),
            ProcEvent::Exit { .. } => None,
        })
        .collect();
    assert_eq!(execs, [(1, b"sh".to_vec()), (s.pid, b"ls".to_vec())]);
    let exits = events
        .iter()
        .filter(|e| matches!(e, ProcEvent::Exit { .. }))
        .count();
    assert_eq!(exits, 2);
    // Nothing while the reports are off.
    m.set_proc_events(false);
    let spec = machine_spec(&m, &[b"sh", b"-c", b"ls"]);
    let s = m.spawn(&mut out, &spec).unwrap();
    machine_settle(&mut m, &mut out, s.stdout, i64::MAX);
    assert!(m.take_proc_events().is_empty());
}
