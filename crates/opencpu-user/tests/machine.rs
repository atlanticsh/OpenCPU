//! Machines: a system booted without a program, where the host starts
//! programs and talks to them through channels and terminals
//! (`Process::boot`, `spawn`, the `channel_*` calls, exit reports,
//! `kill`), uses its files (`fs_*`, host watches), follows what it does
//! (process events, activity, image loads) and saves it (snapshots).

use std::collections::HashSet;
use std::rc::Rc;

use opencpu_user::{
    Activity, BootOptions, Exit, ExitReport, FileType, ForkSpec, Fs, FsEvent, Host, Image, Limit,
    ProcEvent, Process, SnapshotError, SpawnSpec, Stdio, StepStatus, WOULD_BLOCK, WaitReason, Who,
    WriteOptions,
};

/// A host with a clock and randomness, and no terminal: programs only
/// talk through channels. With an image, it hands out each piece from
/// the second time it is asked for, and none while `hold` is set.
#[derive(Default)]
struct MachineHost {
    ticks: i64,
    image: Option<Rc<Vec<u8>>>,
    asked: HashSet<u64>,
    hold: bool,
}

impl Host for MachineHost {
    fn write(&mut self, _fd: i32, _data: &[u8]) -> i64 {
        -9
    }

    fn read(&mut self, _fd: i32, _buf: &mut [u8]) -> i64 {
        WOULD_BLOCK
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
        buf.fill(0x5a);
    }

    fn image_read(&mut self, offset: u64, len: u32) -> Option<Vec<u8>> {
        let image = self.image.as_ref()?;
        if self.asked.insert(offset) || self.hold {
            return None;
        }
        let at = usize::try_from(offset).ok()?;
        image.get(at..at + len as usize).map(<[u8]>::to_vec)
    }
}

fn program(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/programs/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(path).unwrap()
}

/// A machine with the test programs in `/bin` and a user in
/// `/etc/passwd`.
fn machine() -> (Process, MachineHost) {
    let mut fs = Fs::new();
    for name in ["hello", "interact", "machtest", "permtest", "proctest"] {
        fs.write_file(
            format!("/bin/{name}").as_bytes(),
            &program(&format!("{name}.elf")),
            0o755,
        )
        .unwrap();
    }
    fs.write_file(b"/bin/greet", b"#!/bin/hello -v\n", 0o755)
        .unwrap();
    fs.write_file(
        b"/etc/passwd",
        b"root:x:0:0:root:/root:/bin/sh\nuser:x:1000:1000:User:/home/user:/bin/sh\n",
        0o644,
    )
    .unwrap();
    #[allow(unused_mut)]
    let mut m = Process::boot(fs, &BootOptions::default());
    #[cfg(feature = "wasmtime")]
    if JIT.get() {
        m.set_jit(Box::new(opencpu_user::WasmtimeJit::new().unwrap()));
        m.set_jit_threshold(1);
        m.set_jit_limit(300);
    }
    (m, MachineHost::default())
}

thread_local! {
    /// Whether the test runs with the JIT compiling every block.
    static JIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Declares a test and, with the `wasmtime` feature, its variant with
/// the JIT compiling every block from its first run.
macro_rules! tests_with_jit {
    ($($name:ident, $jit:ident;)*) => {$(
        #[test]
        fn $jit() {
            #[cfg(feature = "wasmtime")]
            {
                JIT.set(true);
                $name();
            }
        }
    )*};
}

tests_with_jit! {
    spawns_programs_one_after_another, spawns_programs_one_after_another_jit;
    programs_run_side_by_side, programs_run_side_by_side_jit;
    init_adopts_and_reaps_orphans, init_adopts_and_reaps_orphans_jit;
    reports_the_cpu_limit, reports_the_cpu_limit_jit;
    signals_from_the_host, signals_from_the_host_jit;
    a_blocked_writer_continues_after_the_host_reads, a_blocked_writer_continues_after_the_host_reads_jit;
    a_closed_output_gives_sigpipe, a_closed_output_gives_sigpipe_jit;
    a_terminal_runs_an_interactive_program, a_terminal_runs_an_interactive_program_jit;
    ctrl_c_on_a_terminal_interrupts, ctrl_c_on_a_terminal_interrupts_jit;
    a_resize_reaches_the_program, a_resize_reaches_the_program_jit;
    guest_watchers_see_host_changes, guest_watchers_see_host_changes_jit;
    reports_programs_starting_and_ending, reports_programs_starting_and_ending_jit;
    snapshots_keep_files_and_background_programs, snapshots_keep_files_and_background_programs_jit;
    reads_wait_for_image_pieces, reads_wait_for_image_pieces_jit;
    zygote_forks_each_request, zygote_forks_each_request_jit;
}

fn spec(argv: &[&str]) -> SpawnSpec {
    SpawnSpec {
        argv: argv.iter().map(|a| a.as_bytes().to_vec()).collect(),
        envp: vec![b"PATH=/bin".to_vec()],
        cwd: b"/workspace".to_vec(),
        uid: 1000,
        gid: 1000,
        ..SpawnSpec::default()
    }
}

/// The default user, as the host acts for them.
fn user() -> Who {
    Who::user(1000, 1000)
}

#[test]
fn spawn_spec_has_the_boot_defaults() {
    let (m, _) = machine();
    let s = m.spawn_spec(&[b"ls", b"-l"]);
    assert_eq!(s.argv, [b"ls".to_vec(), b"-l".to_vec()]);
    assert_eq!(
        (s.uid, s.gid, s.cwd.as_slice()),
        (1000, 1000, &b"/workspace"[..])
    );
    assert!(
        s.envp
            .iter()
            .any(|e| e.starts_with(b"PATH=/usr/local/sbin:"))
    );
}

/// Runs until nothing can run, collecting what the output channels hold.
/// Sleeping programs are waited for, as a host waits for the deadline.
fn settle(m: &mut Process, host: &mut MachineHost, outputs: &mut [(u32, Vec<u8>)]) {
    for _ in 0..10_000 {
        let status = m.step(host, 10_000).unwrap();
        for (channel, out) in outputs.iter_mut() {
            while let Ok(Some(data)) = m.channel_read(*channel, 4096) {
                if data.is_empty() {
                    break;
                }
                out.extend_from_slice(&data);
            }
        }
        if status == StepStatus::Blocked {
            match m.timer_deadline() {
                Some(deadline) => host.ticks = host.ticks.max((deadline / 1_000_000) as i64 + 1),
                None => return,
            }
        }
        assert!(
            !matches!(status, StepStatus::Exited(_)),
            "a machine never exits"
        );
    }
    panic!("the machine did not settle");
}

#[test]
fn boot_creates_the_workspace() {
    let (m, _) = machine();
    let fs = m.fs();
    let workspace = fs.node(fs.lookup(opencpu_user::ROOT, b"/workspace", true).unwrap());
    assert_eq!((workspace.uid, workspace.gid), (1000, 1000));
    let home = fs.node(fs.lookup(opencpu_user::ROOT, b"/home/user", true).unwrap());
    assert_eq!((home.uid, home.gid), (1000, 1000));
    assert!(m.is_machine());
}

#[test]
fn an_idle_machine_is_blocked() {
    let (mut m, mut host) = machine();
    assert_eq!(m.step(&mut host, 1000).unwrap(), StepStatus::Blocked);
}

#[test]
fn spawns_programs_one_after_another() {
    let (mut m, mut host) = machine();
    let mut pids = Vec::new();
    for _ in 0..2 {
        let s = m.spawn(&mut host, &spec(&["hello"])).unwrap();
        let mut outputs = [(s.stdout, Vec::new()), (s.stderr, Vec::new())];
        settle(&mut m, &mut host, &mut outputs);
        let [(_, stdout), (_, stderr)] = outputs;
        assert!(
            String::from_utf8(stdout)
                .unwrap()
                .starts_with("Hello, world!\nargc=1\n")
        );
        assert_eq!(stderr, b"to stderr\n");
        let exits = m.take_exits();
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].pid, s.pid);
        assert_eq!(exits[0].exit, Exit::Code(3));
        assert!(exits[0].cpu_ns > 0);
        assert!(exits[0].max_rss_kib > 0);
        // Ended outputs read as end of file, then can be closed.
        assert_eq!(m.channel_read(s.stdout, 10), Ok(None));
        for channel in [s.stdin, s.stdout, s.stderr] {
            m.channel_close(channel).unwrap();
        }
        assert!(!m.is_alive(s.pid));
        pids.push(s.pid);
    }
    assert_eq!(pids, [2, 3]);
    assert!(m.take_exits().is_empty());
}

#[test]
fn programs_run_side_by_side() {
    let (mut m, mut host) = machine();
    let a = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    let b = m.spawn(&mut host, &spec(&["hello", "x"])).unwrap();
    let mut outputs = [(a.stdout, Vec::new()), (b.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    // `hello` ended; `interact` waits for its name.
    assert!(m.is_alive(a.pid));
    assert!(!m.is_alive(b.pid));
    assert!(String::from_utf8_lossy(&outputs[1].1).contains("argc=2"));
    assert_eq!(m.channel_write(a.stdin, b"Ada\n"), Ok(4));
    m.channel_close(a.stdin).unwrap();
    settle(&mut m, &mut host, &mut outputs);
    // Its standard input is a pipe, not a terminal.
    assert_eq!(
        String::from_utf8_lossy(&outputs[0].1),
        "name? hello, Ada!\nnot a terminal\n"
    );
    let exits = m.take_exits();
    let pids: Vec<_> = exits.iter().map(|e| (e.pid, e.exit)).collect();
    assert_eq!(pids, [(b.pid, Exit::Code(3)), (a.pid, Exit::Code(2))]);
}

#[test]
fn input_closed_without_data_is_end_of_file() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    m.channel_close(s.stdin).unwrap();
    let mut outputs = [(s.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    assert_eq!(outputs[0].1, b"name? \nno input\n");
    assert_eq!(m.take_exits()[0].exit, Exit::Code(1));
}

#[test]
fn kill_ends_a_waiting_program() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert_eq!(m.channels_ready(), [s.stdout]);
    assert_eq!(m.channel_read(s.stdout, 100), Ok(Some(b"name? ".to_vec())));
    assert!(m.channels_ready().is_empty());
    m.kill(s.pid, 9).unwrap();
    settle(&mut m, &mut host, &mut []);
    let exits = m.take_exits();
    assert!(matches!(exits[0].exit, Exit::Signal { signal, .. } if signal.number() == 9));
    // Its outputs end; a write to its input finds no reader.
    assert!(m.channels_ready().contains(&s.stdout));
    assert_eq!(m.channel_write(s.stdin, b"x"), Err(-32));
    assert_eq!(m.kill(s.pid, 9), Err(-3), "reaped");
    assert_eq!(m.kill(1, 9), Err(-3), "init runs nothing");
    assert_eq!(m.kill(12345, 0), Err(-3));
}

#[test]
fn spawn_errors_are_execves() {
    let (mut m, mut host) = machine();
    let err =
        |m: &mut Process, host: &mut MachineHost, s: SpawnSpec| m.spawn(host, &s).unwrap_err();
    assert_eq!(err(&mut m, &mut host, spec(&["missing"])), -2, "ENOENT");
    assert_eq!(
        err(&mut m, &mut host, spec(&["/bin/missing"])),
        -2,
        "ENOENT"
    );
    // Not executable.
    m.spawn(&mut host, &spec(&["/bin/hello"])).unwrap();
    let mut s = spec(&["/etc/passwd"]);
    assert_eq!(err(&mut m, &mut host, s.clone()), -13, "EACCES");
    s.argv = vec![b"/bin/hello".to_vec()];
    s.cwd = b"/etc/passwd".to_vec();
    assert_eq!(err(&mut m, &mut host, s.clone()), -20, "ENOTDIR");
    s.cwd = b"/".to_vec();
    s.limits = vec![(0, 2, 1)];
    assert_eq!(
        err(&mut m, &mut host, s.clone()),
        -22,
        "EINVAL: soft above hard"
    );
    s.limits.clear();
    s.argv.clear();
    assert_eq!(err(&mut m, &mut host, s), -22, "EINVAL: no program");
}

#[test]
fn scripts_run_their_interpreter() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["greet", "a"])).unwrap();
    let mut outputs = [(s.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    // `/bin/hello -v /bin/greet a`.
    assert!(String::from_utf8_lossy(&outputs[0].1).contains("argc=4"));
}

#[test]
fn a_full_input_channel_takes_what_fits() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    let big = vec![b'x'; 100_000];
    assert_eq!(m.channel_write(s.stdin, &big), Ok(65536));
    assert_eq!(m.channel_write(s.stdin, b"y"), Ok(0));
    assert_eq!(m.channel_write(s.stdout, b"y"), Err(-9), "EBADF: an output");
    assert_eq!(m.channel_read(s.stdin, 1), Err(-9), "EBADF: an input");
    m.channel_close(s.stdin).unwrap();
    assert_eq!(m.channel_close(s.stdin), Err(-9));
}

/// Runs `machtest MODE` with `limits` until it ends.
fn machtest(mode: &str, limits: Vec<(u32, u64, u64)>) -> (ExitReport, Vec<u8>) {
    let (mut m, mut host) = machine();
    let mut s = spec(&["machtest", mode]);
    s.limits = limits;
    let spawned = m.spawn(&mut host, &s).unwrap();
    let mut outputs = [(spawned.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    let exits = m.take_exits();
    assert_eq!(exits.len(), 1);
    let [(_, out)] = outputs;
    (exits[0], out)
}

fn signal_of(exit: Exit) -> i32 {
    match exit {
        Exit::Signal { signal, .. } => signal.number(),
        Exit::Code(_) => 0,
    }
}

#[test]
fn reports_the_cpu_limit() {
    // RLIMIT_CPU 1 s: SIGXCPU.
    let (report, _) = machtest("c", vec![(0, 1, 2)]);
    assert_eq!(signal_of(report.exit), 24);
    assert_eq!(report.limit, Some(Limit::Cpu));
    assert!(report.cpu_ns >= 1_000_000_000);
}

#[test]
fn reports_the_file_size_limit() {
    let (report, _) = machtest("f", vec![(1, 0, 0)]);
    assert_eq!(signal_of(report.exit), 25);
    assert_eq!(report.limit, Some(Limit::FileSize));
}

#[test]
fn reports_the_memory_limit() {
    let (report, _) = machtest("m", vec![(9, 64 << 20, 64 << 20)]);
    assert_eq!(signal_of(report.exit), 11);
    assert_eq!(report.limit, Some(Limit::Memory));
    // Without the limit the same program ends well.
    let (report, _) = machtest("m", Vec::new());
    assert_eq!((report.exit, report.limit), (Exit::Code(0), None));
}

#[test]
fn init_adopts_and_reaps_orphans() {
    // The child outlives its parent, is adopted by init (pid 1), and
    // writes to the output channel it inherited.
    let (report, out) = machtest("o", Vec::new());
    assert_eq!(report.exit, Exit::Code(0));
    assert_eq!(out, b"1");
}

#[test]
fn signals_from_the_host() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    m.kill(s.pid, 19).unwrap(); // SIGSTOP
    settle(&mut m, &mut host, &mut []);
    assert!(m.is_alive(s.pid));
    m.kill(s.pid, 18).unwrap(); // SIGCONT
    m.kill(s.pid, 15).unwrap(); // SIGTERM
    settle(&mut m, &mut host, &mut []);
    assert_eq!(signal_of(m.take_exits()[0].exit), 15);
    assert_eq!(m.kill(s.pid, 65), Err(-22));
}

#[test]
fn programs_run_as_the_requested_user() {
    for (uid, line) in [
        (1000, "uids 1000 1000 1000, gids 1000 1000 1000"),
        (0, "uids 0 0 0, gids 0 0 0"),
    ] {
        let (mut m, mut host) = machine();
        let mut s = spec(&["permtest"]);
        (s.uid, s.gid) = (uid, uid);
        let spawned = m.spawn(&mut host, &s).unwrap();
        let mut outputs = [(spawned.stdout, Vec::new())];
        settle(&mut m, &mut host, &mut outputs);
        let out = String::from_utf8_lossy(&outputs[0].1).into_owned();
        assert_eq!(out.lines().next(), Some(line), "{out}");
    }
}

#[test]
fn proc_lists_init() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    let names: Vec<Vec<u8>> = m
        .fs_readdir(&mut host, b"/proc", &Who::root())
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&b"1".to_vec()), "{names:?}");
    assert!(names.contains(&s.pid.to_string().into_bytes()));
    assert_eq!(
        m.fs_read(&mut host, b"/proc/1/comm", &user()).unwrap(),
        b"init\n"
    );
    let status = m.fs_read(
        &mut host,
        format!("/proc/{}/status", s.pid).as_bytes(),
        &user(),
    );
    assert!(String::from_utf8_lossy(&status.unwrap()).contains("PPid:\t1\n"));
}

#[test]
fn root_writes_etc_and_users_cannot() {
    let (mut m, mut host) = machine();
    let opts = WriteOptions::default();
    assert_eq!(
        m.fs_write(&mut host, b"/etc/motd", b"hi\n", opts, &user()),
        Err(-13)
    );
    assert_eq!(
        m.fs_write(&mut host, b"/etc/passwd", b"", opts, &user()),
        Err(-13)
    );
    m.fs_write(&mut host, b"/etc/motd", b"hi\n", opts, &Who::root())
        .unwrap();
    let stat = m.fs_stat(&mut host, b"/etc/motd", true, &user()).unwrap();
    assert_eq!((stat.uid, stat.mode, stat.size), (0, 0o100644, 3));
}

#[test]
fn host_file_operations() {
    let (mut m, mut host) = machine();
    let u = user();
    let opts = WriteOptions::default();
    // Write, add, read.
    m.fs_write(&mut host, b"/workspace/a.txt", b"one\n", opts, &u)
        .unwrap();
    let append = WriteOptions {
        append: true,
        ..opts
    };
    m.fs_write(&mut host, b"/workspace/a.txt", b"two\n", append, &u)
        .unwrap();
    assert_eq!(
        m.fs_read(&mut host, b"/workspace/a.txt", &u).unwrap(),
        b"one\ntwo\n"
    );
    m.fs_write(&mut host, b"/workspace/a.txt", b"3\n", opts, &u)
        .unwrap();
    assert_eq!(
        m.fs_read(&mut host, b"/workspace/a.txt", &u).unwrap(),
        b"3\n"
    );
    // Parents on request only.
    assert_eq!(
        m.fs_write(&mut host, b"/workspace/x/y/b", b"", opts, &u),
        Err(-2)
    );
    let parents = WriteOptions {
        parents: true,
        mode: 0o600,
        ..opts
    };
    m.fs_write(&mut host, b"/workspace/x/y/b", b"b", parents, &u)
        .unwrap();
    let stat = m.fs_stat(&mut host, b"/workspace/x/y/b", true, &u).unwrap();
    assert_eq!(
        (stat.kind, stat.mode, stat.uid, stat.gid),
        (FileType::File, 0o100600, 1000, 1000)
    );
    let dir = m.fs_stat(&mut host, b"/workspace/x", true, &u).unwrap();
    assert_eq!((dir.kind, dir.mode & 0o7777), (FileType::Dir, 0o755));
    // Directories.
    m.fs_mkdir(&mut host, b"/workspace/d", false, 0o750, &u)
        .unwrap();
    assert_eq!(
        m.fs_mkdir(&mut host, b"/workspace/d", false, 0o750, &u),
        Err(-17)
    );
    m.fs_mkdir(&mut host, b"/workspace/d", true, 0o750, &u)
        .unwrap();
    m.fs_mkdir(&mut host, b"/workspace/p/q/r", true, 0o700, &u)
        .unwrap();
    assert_eq!(
        m.fs_mkdir(&mut host, b"/workspace/a.txt/z", true, 0o700, &u),
        Err(-20)
    );
    assert_eq!(
        m.fs_mkdir(&mut host, b"/workspace/a.txt", true, 0o700, &u),
        Err(-17)
    );
    let entries: Vec<(Vec<u8>, FileType)> = m
        .fs_readdir(&mut host, b"/workspace", &u)
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.kind))
        .collect();
    assert_eq!(
        entries,
        [
            (b"a.txt".to_vec(), FileType::File),
            (b"d".to_vec(), FileType::Dir),
            (b"p".to_vec(), FileType::Dir),
            (b"x".to_vec(), FileType::Dir),
        ]
    );
    assert_eq!(m.fs_readdir(&mut host, b"/workspace/a.txt", &u), Err(-20));
    assert_eq!(m.fs_read(&mut host, b"/workspace/d", &u), Err(-21));
    // Rename, chmod, remove.
    m.fs_rename(&mut host, b"/workspace/a.txt", b"/workspace/d/c.txt", &u)
        .unwrap();
    assert_eq!(m.fs_read(&mut host, b"/workspace/a.txt", &u), Err(-2));
    m.fs_chmod(&mut host, b"/workspace/d/c.txt", 0o400, &u)
        .unwrap();
    assert_eq!(
        m.fs_write(&mut host, b"/workspace/d/c.txt", b"", opts, &u),
        Err(-13)
    );
    assert_eq!(
        m.fs_remove(&mut host, b"/workspace/p", false, &u),
        Err(-39),
        "ENOTEMPTY"
    );
    m.fs_remove(&mut host, b"/workspace/p", true, &u).unwrap();
    m.fs_remove(&mut host, b"/workspace/d/c.txt", false, &u)
        .unwrap();
    m.fs_remove(&mut host, b"/workspace/d", false, &u).unwrap();
    assert_eq!(m.fs_remove(&mut host, b"/workspace/d", false, &u), Err(-2));
    // Another user's files: root's.
    assert_eq!(m.fs_readdir(&mut host, b"/root", &u), Err(-13));
    assert_eq!(
        m.fs_stat(&mut host, b"/root/x", true, &u),
        Err(-13),
        "search permission"
    );
    assert_eq!(m.fs_chmod(&mut host, b"/etc/passwd", 0o777, &u), Err(-1));
    assert_eq!(m.fs_remove(&mut host, b"/etc/passwd", false, &u), Err(-13));
    assert_eq!(
        m.fs_rename(&mut host, b"/etc/passwd", b"/workspace/p", &u),
        Err(-13)
    );
    assert_eq!(m.fs_mkdir(&mut host, b"/etc/x", false, 0o755, &u), Err(-13));
    m.fs_mkdir(&mut host, b"/etc/x", false, 0o755, &Who::root())
        .unwrap();
    m.fs_chmod(&mut host, b"/etc/passwd", 0o600, &Who::root())
        .unwrap();
    assert_eq!(m.fs_read(&mut host, b"/etc/passwd", &u), Err(-13));
    // Root reads anything, but symbolic links are not followed by lstat.
    m.fs_mkdir(&mut host, b"/workspace/link-target", false, 0o755, &u)
        .unwrap();
    m.fs_mut().write_file(b"/workspace/l", b"", 0o644).unwrap();
    assert_eq!(
        m.fs_stat(&mut host, b"/workspace/l", false, &Who::root())
            .unwrap()
            .kind,
        FileType::File
    );
}

/// Runs a host watch's changes through `take_fs_events` as `(mask, path)`.
fn events(m: &mut Process) -> Vec<(u32, String)> {
    m.take_fs_events()
        .into_iter()
        .map(|e| (e.mask, String::from_utf8(e.path).unwrap()))
        .collect()
}

#[test]
fn host_watches_see_host_and_guest_changes() {
    let (mut m, mut host) = machine();
    let u = user();
    let opts = WriteOptions::default();
    let w = m.host_watch(b"/workspace", true).unwrap();
    m.fs_write(&mut host, b"/workspace/page.html", b"<p>", opts, &u)
        .unwrap();
    m.fs_mkdir(&mut host, b"/workspace/src", false, 0o755, &u)
        .unwrap();
    // A new directory is watched at once.
    m.fs_write(&mut host, b"/workspace/src/a.js", b"1", opts, &u)
        .unwrap();
    let all = m.take_fs_events();
    assert!(all.iter().all(|e| e.watch == w));
    let got: Vec<(u32, String)> = all
        .into_iter()
        .map(|e| (e.mask, String::from_utf8(e.path).unwrap()))
        .collect();
    let dir = FsEvent::ISDIR;
    assert_eq!(
        got,
        [
            (FsEvent::CREATE, "page.html".into()),
            (FsEvent::MODIFY, "page.html".into()),
            (FsEvent::CLOSE_WRITE, "page.html".into()),
            (FsEvent::CREATE | dir, "src".into()),
            (FsEvent::CREATE, "src/a.js".into()),
            (FsEvent::MODIFY, "src/a.js".into()),
            (FsEvent::CLOSE_WRITE, "src/a.js".into()),
        ]
    );
    m.fs_write(&mut host, b"/workspace/src/a.js", b"2", opts, &u)
        .unwrap();
    assert_eq!(
        events(&mut m),
        [
            (FsEvent::MODIFY, "src/a.js".into()),
            (FsEvent::CLOSE_WRITE, "src/a.js".into())
        ]
    );
    // A program's changes: `machtest f` writes `f` in its directory.
    let mut s = spec(&["machtest", "f"]);
    s.cwd = b"/workspace/src".to_vec();
    m.spawn(&mut host, &s).unwrap();
    settle(&mut m, &mut host, &mut []);
    let got = events(&mut m);
    assert_eq!(got[0], (FsEvent::CREATE, "src/f".into()));
    assert!(got.contains(&(FsEvent::MODIFY, "src/f".into())));
    assert_eq!(got.last(), Some(&(FsEvent::CLOSE_WRITE, "src/f".into())));
    // A rename pairs its halves.
    m.fs_rename(&mut host, b"/workspace/src/f", b"/workspace/g", &u)
        .unwrap();
    let moved = m.take_fs_events();
    assert_eq!(moved.len(), 2);
    assert_eq!(
        (moved[0].mask, &moved[0].path[..]),
        (FsEvent::MOVED_FROM, &b"src/f"[..])
    );
    assert_eq!(
        (moved[1].mask, &moved[1].path[..]),
        (FsEvent::MOVED_TO, &b"g"[..])
    );
    assert_eq!(moved[0].cookie, moved[1].cookie);
    // A directory moved in: what it holds is reported as created, and it
    // is followed; moved within, it is followed at its new place; moved
    // out, it is not.
    let parents = WriteOptions {
        parents: true,
        ..opts
    };
    m.fs_write(&mut host, b"/tmp/lib/sub/x.js", b"", parents, &u)
        .unwrap();
    m.fs_rename(&mut host, b"/tmp/lib", b"/workspace/lib", &u)
        .unwrap();
    m.fs_write(&mut host, b"/workspace/lib/sub/y.js", b"", opts, &u)
        .unwrap();
    m.fs_rename(&mut host, b"/workspace/lib", b"/workspace/src/lib", &u)
        .unwrap();
    m.fs_write(&mut host, b"/workspace/src/lib/sub/z.js", b"", opts, &u)
        .unwrap();
    m.fs_rename(&mut host, b"/workspace/src/lib", b"/tmp/out", &u)
        .unwrap();
    m.fs_write(&mut host, b"/tmp/out/sub/w.js", b"", opts, &u)
        .unwrap();
    let got: Vec<(u32, String)> = events(&mut m)
        .into_iter()
        .filter(|(mask, _)| mask & (FsEvent::MODIFY | FsEvent::CLOSE_WRITE) == 0)
        .collect();
    assert_eq!(
        got,
        [
            (FsEvent::MOVED_TO | dir, "lib".into()),
            (FsEvent::CREATE | dir, "lib/sub".into()),
            (FsEvent::CREATE, "lib/sub/x.js".into()),
            (FsEvent::CREATE, "lib/sub/y.js".into()),
            (FsEvent::MOVED_FROM | dir, "lib".into()),
            (FsEvent::MOVED_TO | dir, "src/lib".into()),
            (FsEvent::CREATE, "src/lib/sub/z.js".into()),
            (FsEvent::MOVED_FROM | dir, "src/lib".into()),
        ]
    );
    // Removing a directory; then the watched one itself.
    m.fs_remove(&mut host, b"/workspace/src", true, &u).unwrap();
    assert_eq!(
        events(&mut m),
        [
            (FsEvent::DELETE, "src/a.js".into()),
            (FsEvent::DELETE | dir, "src".into())
        ]
    );
    m.fs_mkdir(&mut host, b"/tmp/w", false, 0o755, &u).unwrap();
    let w2 = m.host_watch(b"/tmp/w", false).unwrap();
    m.fs_remove(&mut host, b"/tmp/w", false, &u).unwrap();
    let gone = m.take_fs_events();
    assert_eq!(gone.len(), 1);
    assert_eq!(
        (gone[0].watch, gone[0].mask, gone[0].path.len()),
        (w2, FsEvent::DELETE_SELF, 0)
    );
    // Unwatched: nothing more.
    m.host_unwatch(w).unwrap();
    assert_eq!(m.host_unwatch(w), Err(-22));
    m.fs_write(&mut host, b"/workspace/h", b"", opts, &u)
        .unwrap();
    assert!(m.take_fs_events().is_empty());
    assert_eq!(m.host_watch(b"/missing", false), Err(-2));
}

#[test]
fn guest_watchers_see_host_changes() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["machtest", "i"])).unwrap();
    let mut outputs = [(s.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    assert!(m.is_alive(s.pid), "waits for an event");
    m.fs_write(
        &mut host,
        b"/workspace/a.txt",
        b"hi",
        WriteOptions::default(),
        &user(),
    )
    .unwrap();
    settle(&mut m, &mut host, &mut outputs);
    assert_eq!(m.take_exits()[0].exit, Exit::Code(0));
    // struct inotify_event records: wd, mask, cookie, len, name.
    let out = &outputs[0].1;
    let mut masks = Vec::new();
    let mut at = 0;
    while at + 16 <= out.len() {
        let word = |i: usize| u32::from_le_bytes(out[at + i..at + i + 4].try_into().unwrap());
        let len = word(12) as usize;
        let name = &out[at + 16..at + 16 + len];
        assert_eq!(name.split(|&c| c == 0).next(), Some(&b"a.txt"[..]));
        masks.push(word(4));
        at += 16 + len;
    }
    assert_eq!(
        masks,
        [0x100, 0x2, 0x8],
        "IN_CREATE, IN_MODIFY, IN_CLOSE_WRITE"
    );
}

#[test]
fn a_blocked_writer_continues_after_the_host_reads() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["machtest", "w"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    // The pipe is full: the writer waits for the host.
    assert!(m.is_alive(s.pid));
    assert_eq!(
        m.activity(),
        Activity::Waiting {
            pid: s.pid,
            on: WaitReason::Output
        }
    );
    assert_eq!(m.channels_ready(), [s.stdout]);
    let mut total = 0;
    while let Some(data) = m.channel_read(s.stdout, 65536).unwrap() {
        total += data.len();
        if data.is_empty() {
            settle(&mut m, &mut host, &mut []);
        }
    }
    assert_eq!(total, 128 * 1024);
    assert_eq!(m.take_exits()[0].exit, Exit::Code(0));
}

#[test]
fn a_closed_output_gives_sigpipe() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &spec(&["machtest", "w"])).unwrap();
    m.channel_close(s.stdout).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert_eq!(signal_of(m.take_exits()[0].exit), 13);
}

/// Reads what a terminal shows until the machine settles.
fn screen(m: &mut Process, host: &mut MachineHost, channel: u32) -> String {
    let mut outputs = [(channel, Vec::new())];
    settle(m, host, &mut outputs);
    String::from_utf8_lossy(&outputs[0].1).into_owned()
}

fn terminal(argv: &[&str]) -> SpawnSpec {
    SpawnSpec {
        stdio: Stdio::Terminal { rows: 24, cols: 80 },
        ..spec(argv)
    }
}

#[test]
fn a_terminal_runs_an_interactive_program() {
    let (mut m, mut host) = machine();
    m.set_proc_events(true);
    let s = m.spawn(&mut host, &terminal(&["interact"])).unwrap();
    assert_eq!((s.stdin, s.stdout), (s.stderr, s.stderr), "one channel");
    assert_eq!(
        screen(&mut m, &mut host, s.stdout),
        "terminal 80x24\r\nname? "
    );
    // Typed keys are echoed and edited by the line discipline.
    assert_eq!(m.channel_write(s.stdin, b"Anx\x7fa\r"), Ok(6));
    assert_eq!(
        screen(&mut m, &mut host, s.stdout),
        "Anx\x08 \x08a\r\nhello, Ana!\r\npress keys, q to quit\r\n"
    );
    m.channel_write(s.stdin, b"aq").unwrap();
    assert_eq!(screen(&mut m, &mut host, s.stdout), "key 97\r\nbye\r\n");
    assert_eq!(m.take_exits()[0].exit, Exit::Code(0));
    // Every program has closed it: the end of file.
    assert_eq!(m.channels_ready(), [s.stdout]);
    assert_eq!(m.channel_read(s.stdout, 10), Ok(None));
    assert!(matches!(
        &m.take_proc_events()[0],
        ProcEvent::Exec {
            tty: true,
            uid: 1000,
            ..
        }
    ));
    assert_eq!(m.channel_resize(s.stdout + 100, 1, 1), Err(-9));
    m.channel_close(s.stdout).unwrap();
    let pipes = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    assert_eq!(m.channel_resize(pipes.stdout, 1, 1), Err(-25), "ENOTTY");
}

#[test]
fn ctrl_c_on_a_terminal_interrupts() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &terminal(&["interact"])).unwrap();
    screen(&mut m, &mut host, s.stdout);
    m.channel_write(s.stdin, b"\x03").unwrap();
    assert_eq!(screen(&mut m, &mut host, s.stdout), "^C");
    assert_eq!(signal_of(m.take_exits()[0].exit), 2);
    // Closing a terminal hangs it up: its program gets SIGHUP.
    let s = m.spawn(&mut host, &terminal(&["interact"])).unwrap();
    screen(&mut m, &mut host, s.stdout);
    m.channel_close(s.stdout).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert_eq!(signal_of(m.take_exits()[0].exit), 1);
}

#[test]
fn a_resize_reaches_the_program() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &terminal(&["machtest", "s"])).unwrap();
    let mut outputs = [(s.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    assert_eq!(outputs[0].1, [24, 0, 80, 0, 0, 0, 0, 0]);
    m.channel_resize(s.stdout, 50, 132).unwrap();
    m.channel_write(s.stdin, b"x\r").unwrap();
    settle(&mut m, &mut host, &mut outputs);
    // The echo, the new size, and SIGWINCH pending (bit 27).
    assert_eq!(
        outputs[0].1[8..],
        [
            b'x', b'\r', b'\n', 50, 0, 132, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0
        ]
    );
}

#[test]
fn reports_programs_starting_and_ending() {
    let (mut m, mut host) = machine();
    // Off by default.
    let s = m.spawn(&mut host, &spec(&["hello"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert!(m.take_proc_events().is_empty());
    m.channel_close(s.stdin).unwrap();
    m.set_proc_events(true);
    let s = m.spawn(&mut host, &spec(&["/bin/proctest"])).unwrap();
    let mut outputs = [(s.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    assert_eq!(
        String::from_utf8_lossy(&outputs[0].1),
        String::from_utf8_lossy(&program("proctest.out"))
    );
    let events = m.take_proc_events();
    let execs: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ProcEvent::Exec {
                pid,
                ppid,
                argv,
                cwd,
                uid,
                tty,
            } => {
                assert_eq!(
                    (cwd.as_slice(), *uid, *tty),
                    (&b"/workspace"[..], 1000, false)
                );
                Some((*pid, *ppid, argv.clone()))
            }
            ProcEvent::Exit { .. } => None,
        })
        .collect();
    let argv = |a: &[&str]| a.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>();
    assert_eq!(execs[0], (s.pid, 1, argv(&["/bin/proctest"])));
    assert!(
        execs[1..]
            .iter()
            .any(|(_, ppid, a)| *ppid == s.pid && *a == argv(&["/bin/proctest", "child", "x"])),
        "{execs:?}"
    );
    // Every process that started ended, the spawned one last.
    let exits: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ProcEvent::Exit { pid, exit, .. } => Some((*pid, *exit)),
            ProcEvent::Exec { .. } => None,
        })
        .collect();
    assert_eq!(exits.last().map(|e| e.0), Some(s.pid));
    for (pid, ..) in &execs {
        assert!(exits.iter().any(|e| e.0 == *pid));
    }
    m.set_proc_events(false);
    m.spawn(&mut host, &spec(&["hello"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert!(m.take_proc_events().is_empty());
}

#[test]
fn activity_follows_the_machine() {
    let (mut m, mut host) = machine();
    assert_eq!(m.activity(), Activity::Idle);
    let s = m.spawn(&mut host, &spec(&["interact"])).unwrap();
    assert_eq!(m.activity(), Activity::Running);
    settle(&mut m, &mut host, &mut []);
    assert_eq!(
        m.activity(),
        Activity::Waiting {
            pid: s.pid,
            on: WaitReason::Input
        }
    );
    m.kill(s.pid, 19).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert_eq!(
        m.activity(),
        Activity::Waiting {
            pid: s.pid,
            on: WaitReason::Other
        }
    );
    m.kill(s.pid, 9).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert_eq!(m.activity(), Activity::Idle);
}

#[test]
fn snapshots_keep_files_and_background_programs() {
    let (mut m, mut host) = machine();
    m.set_proc_events(true);
    let s = m.spawn(&mut host, &spec(&["machtest", "b"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    // The parent ended; its child runs on in the background.
    assert_eq!(m.take_exits()[0].exit, Exit::Code(0));
    let child = s.pid + 1;
    assert!(m.is_alive(child));
    m.fs_write(
        &mut host,
        b"/workspace/notes.txt",
        b"kept",
        WriteOptions::default(),
        &user(),
    )
    .unwrap();
    let w = m.host_watch(b"/workspace", true).unwrap();
    // Not while the host holds channels.
    assert!(matches!(
        m.snapshot(&mut host, b""),
        Err(SnapshotError::Unsupported(_))
    ));
    for channel in [s.stdin, s.stdout, s.stderr] {
        m.channel_close(channel).unwrap();
    }
    let events = m.take_proc_events();
    let snap = m.snapshot(&mut host, b"note").unwrap();
    let (mut r, note) = Process::restore(&snap, &mut host).unwrap();
    assert_eq!(note, b"note");
    assert!(r.is_machine());
    assert_eq!(
        r.fs_read(&mut host, b"/workspace/notes.txt", &user())
            .unwrap(),
        b"kept"
    );
    assert!(r.is_alive(child));
    settle(&mut r, &mut host, &mut []);
    // `ppoll` without descriptors or a timeout.
    assert_eq!(
        r.activity(),
        Activity::Waiting {
            pid: child,
            on: WaitReason::Other
        }
    );
    // It goes on: the watch, the reports, new programs, kill.
    r.fs_write(
        &mut host,
        b"/workspace/n2",
        b"",
        WriteOptions::default(),
        &user(),
    )
    .unwrap();
    let fs_events = r.take_fs_events();
    assert_eq!(
        (fs_events[0].watch, &fs_events[0].path[..]),
        (w, &b"n2"[..])
    );
    let t = r.spawn(&mut host, &spec(&["hello"])).unwrap();
    assert_eq!(t.pid, child + 1);
    assert!(t.stdin > s.stderr, "channel ids are not reused");
    settle(&mut r, &mut host, &mut []);
    assert_eq!(r.take_exits()[0].pid, t.pid);
    assert!(r.take_proc_events().len() == 2, "{events:?}");
    r.kill(child, 9).unwrap();
    settle(&mut r, &mut host, &mut []);
    assert!(!r.is_alive(child));
    assert!(r.take_exits().is_empty(), "the host did not start it");
}

#[test]
fn snapshots_refuse_terminals() {
    let (mut m, mut host) = machine();
    let s = m.spawn(&mut host, &terminal(&["interact"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    assert!(matches!(
        m.snapshot(&mut host, b""),
        Err(SnapshotError::Unsupported(_))
    ));
    m.kill(s.pid, 9).unwrap();
    settle(&mut m, &mut host, &mut []);
    m.channel_close(s.stdin).unwrap();
    settle(&mut m, &mut host, &mut []);
    m.snapshot(&mut host, b"").unwrap();
}

fn zstd_fast(data: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
}

/// A machine over an image holding the test programs and a file, whose
/// pieces the host hands out from their second request.
fn image_machine() -> (Process, MachineHost) {
    let (template, _) = machine();
    let mut fs = Fs::empty();
    for name in ["bin/machtest", "bin/hello", "etc/passwd"] {
        let data = template
            .fs()
            .read_file(format!("/{name}").as_bytes())
            .unwrap()
            .to_vec();
        fs.write_file(name.as_bytes(), &data, 0o755).unwrap();
    }
    // The file programs read comes after more than a piece of the image
    // (256 KiB): it is in a piece of its own.
    fs.write_file(b"opt/filler", &vec![7; 600 << 10], 0o644)
        .unwrap();
    fs.write_file(b"srv/motd", b"welcome\n", 0o644).unwrap();
    let bytes = Image::build(&fs, zstd_fast).unwrap();
    let image = Image::open(&bytes[..Image::index_end(&bytes).unwrap()]).unwrap();
    let m = Process::boot(image.mount(), &BootOptions::default());
    let host = MachineHost {
        image: Some(Rc::new(bytes)),
        ..MachineHost::default()
    };
    (m, host)
}

#[test]
fn reads_wait_for_image_pieces() {
    let (mut m, mut host) = image_machine();
    #[cfg(feature = "wasmtime")]
    if JIT.get() {
        m.set_jit(Box::new(opencpu_user::WasmtimeJit::new().unwrap()));
        m.set_jit_threshold(1);
    }
    // The start waits for the program's pieces.
    let s = loop {
        match m.spawn(&mut host, &spec(&["machtest", "r", "/srv/motd"])) {
            Err(e) if opencpu_user::is_pending(e) => continue,
            r => break r.unwrap(),
        }
    };
    let loads = m.take_image_loads();
    let paths: Vec<&[u8]> = loads.iter().map(|l| l.path.as_slice()).collect();
    assert_eq!(paths, [&b"/etc/passwd"[..], b"/bin/machtest"]);
    assert!(loads.iter().all(|l| l.pid == Some(s.pid) && l.bytes > 0));
    // Its read waits too.
    host.hold = true;
    let mut outputs = [(s.stdout, Vec::new())];
    settle(&mut m, &mut host, &mut outputs);
    assert_eq!(
        m.activity(),
        Activity::Waiting {
            pid: s.pid,
            on: WaitReason::Image {
                path: b"/srv/motd".to_vec()
            }
        }
    );
    host.hold = false;
    settle(&mut m, &mut host, &mut outputs);
    assert_eq!(outputs[0].1, b"welcome\n");
    let loads = m.take_image_loads();
    assert_eq!(loads.len(), 1);
    assert_eq!((loads[0].bytes, loads[0].pid), (8, Some(s.pid)));
    // The host's own reads wait the same way.
    host.hold = true;
    let filler = m.fs_read(&mut host, b"/opt/filler", &user());
    assert!(opencpu_user::is_pending(filler.unwrap_err()));
    host.hold = false;
    let filler = m.fs_read(&mut host, b"/opt/filler", &user()).unwrap();
    assert_eq!(filler, vec![7; 600 << 10]);
    assert_eq!(m.take_image_loads()[0].pid, None);
    // Appending to a file still in the image keeps what it held.
    let append = WriteOptions {
        append: true,
        ..WriteOptions::default()
    };
    m.fs_write(&mut host, b"/bin/hello", b"!", append, &Who::root())
        .unwrap();
    let mut hello = program("hello.elf");
    hello.push(b'!');
    assert_eq!(m.fs_read(&mut host, b"/bin/hello", &user()).unwrap(), hello);
}

#[test]
fn boot_keeps_an_existing_workspace() {
    let mut fs = Fs::new();
    fs.mkdir_all(b"/workspace", 0o700).unwrap();
    let m = Process::boot(fs, &BootOptions::default());
    let ws = m.fs().node(
        m.fs()
            .lookup(opencpu_user::ROOT, b"/workspace", true)
            .unwrap(),
    );
    assert_eq!((ws.uid, ws.perm), (0, 0o700));
}

#[test]
fn writes_through_a_dangling_link_make_its_target() {
    let (mut m, mut host) = machine();
    let u = user();
    m.fs_mkdir(&mut host, b"/workspace/build", false, 0o755, &u)
        .unwrap();
    let ws = m
        .fs()
        .lookup(opencpu_user::ROOT, b"/workspace", true)
        .unwrap();
    m.fs_mut()
        .create(
            ws,
            b"out",
            opencpu_user::NodeKind::Symlink(b"build/out.txt".to_vec()),
            0o777,
        )
        .unwrap();
    m.fs_write(
        &mut host,
        b"/workspace/out",
        b"x",
        WriteOptions::default(),
        &u,
    )
    .unwrap();
    assert_eq!(
        m.fs_read(&mut host, b"/workspace/build/out.txt", &u)
            .unwrap(),
        b"x"
    );
}

#[test]
fn only_recursive_watches_hear_of_a_moved_in_tree() {
    let (mut m, mut host) = machine();
    let u = user();
    let opts = WriteOptions {
        parents: true,
        ..WriteOptions::default()
    };
    m.fs_mkdir(&mut host, b"/workspace/lib", false, 0o755, &u)
        .unwrap();
    let all = m.host_watch(b"/workspace", true).unwrap();
    let lib = m.host_watch(b"/workspace/lib", false).unwrap();
    m.fs_write(&mut host, b"/tmp/pkg/a.js", b"", opts, &u)
        .unwrap();
    m.fs_rename(&mut host, b"/tmp/pkg", b"/workspace/lib/pkg", &u)
        .unwrap();
    let got: Vec<(u32, u32, String)> = m
        .take_fs_events()
        .into_iter()
        .map(|e| (e.watch, e.mask, String::from_utf8(e.path).unwrap()))
        .collect();
    let dir = FsEvent::ISDIR;
    assert_eq!(
        got,
        [
            (all, FsEvent::MOVED_TO | dir, "lib/pkg".into()),
            (lib, FsEvent::MOVED_TO | dir, "pkg".into()),
            (all, FsEvent::CREATE, "lib/pkg/a.js".into()),
        ]
    );
}

fn fork_spec(request: &[u8]) -> ForkSpec {
    ForkSpec {
        argv: vec![b"machtest".to_vec(), b"child".to_vec()],
        request: request.to_vec(),
        request_fd: 3,
        uid: 1000,
        gid: 1000,
        limits: Vec::new(),
    }
}

#[test]
fn zygote_forks_each_request() {
    let (mut m, mut host) = machine();
    m.set_proc_events(true);
    let z = m.spawn(&mut host, &spec(&["machtest", "z"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    // The zygote waits on its own pipe, holding no host channel.
    for channel in [z.stdin, z.stdout, z.stderr] {
        m.channel_close(channel).unwrap();
    }
    assert!(m.is_alive(z.pid));
    m.take_proc_events();
    let mut children = Vec::new();
    for request in [&b"first"[..], b"second request"] {
        let c = m.spawn_fork(&mut host, z.pid, &fork_spec(request)).unwrap();
        let mut outputs = [(c.stdout, Vec::new())];
        settle(&mut m, &mut host, &mut outputs);
        let [(_, out)] = outputs;
        assert_eq!(out, request);
        let exits = m.take_exits();
        assert_eq!(
            (exits.len(), exits[0].pid, exits[0].exit),
            (1, c.pid, Exit::Code(0))
        );
        children.push(c.pid);
        for channel in [c.stdin, c.stdout, c.stderr] {
            m.channel_close(channel).unwrap();
        }
    }
    assert_ne!(children[0], children[1]);
    assert!(m.is_alive(z.pid), "the zygote goes on waiting");
    let events = m.take_proc_events();
    assert!(
        matches!(&events[0], ProcEvent::Exec { pid, ppid: 1, argv, .. }
            if *pid == children[0] && argv[1] == b"child"),
        "{events:?}"
    );
    // A machine holding a zygote can be saved, and the restored zygote
    // forks as well.
    let snap = m.snapshot(&mut host, b"").unwrap();
    let (mut r, _) = Process::restore(&snap, &mut host).unwrap();
    let c = r
        .spawn_fork(&mut host, z.pid, &fork_spec(b"after"))
        .unwrap();
    let mut outputs = [(c.stdout, Vec::new())];
    settle(&mut r, &mut host, &mut outputs);
    assert_eq!(outputs[0].1, b"after");
}

#[test]
fn spawn_fork_refuses_what_it_cannot_fork() {
    let (mut m, mut host) = machine();
    // Not waiting: a running program.
    let busy = m.spawn(&mut host, &spec(&["machtest", "c"])).unwrap();
    m.step(&mut host, 1_000).unwrap();
    assert_eq!(
        m.spawn_fork(&mut host, busy.pid, &fork_spec(b"x")).err(),
        Some(-22)
    );
    m.kill(busy.pid, 9).unwrap();
    let z = m.spawn(&mut host, &spec(&["machtest", "z"])).unwrap();
    settle(&mut m, &mut host, &mut []);
    // Another user, a missing process, init, a request too large.
    let mut root = fork_spec(b"x");
    root.uid = 0;
    assert_eq!(m.spawn_fork(&mut host, z.pid, &root).err(), Some(-1));
    assert_eq!(
        m.spawn_fork(&mut host, 99, &fork_spec(b"x")).err(),
        Some(-3)
    );
    assert_eq!(m.spawn_fork(&mut host, 1, &fork_spec(b"x")).err(), Some(-3));
    let big = vec![b'x'; 70_000];
    assert_eq!(
        m.spawn_fork(&mut host, z.pid, &fork_spec(&big)).err(),
        Some(-22)
    );
}
