//! Runs real executables through `Process` and checks their output against
//! qemu-riscv64's (recorded by the `build.sh` scripts).

use std::collections::VecDeque;

use opencpu_user::{
    Exit, Fs, Host, Ino, LoadError, Process, ROOT, Signal, StepStatus, WOULD_BLOCK,
};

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
    /// This machine's network, for the tests that reach outside.
    #[cfg(feature = "host-net")]
    net: Option<opencpu_user::HostNet>,
    /// The network through a Wisp proxy instead (`WispServer`).
    #[cfg(feature = "host-net")]
    wisp: Option<opencpu_user::WispNet>,
    /// The bytes of the image the file system was mounted from.
    image: Option<std::rc::Rc<Vec<u8>>>,
    /// Pieces of it asked for: the first request for each finds it on its
    /// way, as over a network.
    asked: std::collections::HashSet<u64>,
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

    fn image_read(&mut self, offset: u64, len: u32) -> Option<Vec<u8>> {
        let image = self.image.as_ref()?;
        if self.asked.insert(offset) {
            return None;
        }
        let at = usize::try_from(offset).ok()?;
        image.get(at..at + len as usize).map(<[u8]>::to_vec)
    }

    #[cfg(feature = "host-net")]
    fn tcp_connect(&mut self, addr: std::net::SocketAddr) -> Result<u64, i64> {
        match (&mut self.wisp, &mut self.net) {
            (Some(w), _) => w.tcp_connect(addr),
            (_, Some(n)) => n.tcp_connect(addr),
            _ => Err(-101),
        }
    }

    #[cfg(feature = "host-net")]
    fn udp_open(&mut self) -> Result<u64, i64> {
        match (&mut self.wisp, &mut self.net) {
            (Some(w), _) => w.udp_open(),
            (_, Some(n)) => n.udp_open(),
            _ => Err(-101),
        }
    }

    #[cfg(feature = "host-net")]
    fn net_send(&mut self, handle: u64, data: &[u8], to: Option<std::net::SocketAddr>) -> i64 {
        match &mut self.wisp {
            Some(w) => w.net_send(handle, data, to),
            None => self.net.as_mut().unwrap().net_send(handle, data, to),
        }
    }

    #[cfg(feature = "host-net")]
    fn net_recv(
        &mut self,
        handle: u64,
        buf: &mut [u8],
        peek: bool,
    ) -> (i64, Option<std::net::SocketAddr>) {
        match &mut self.wisp {
            Some(w) => w.net_recv(handle, buf, peek),
            None => self.net.as_mut().unwrap().net_recv(handle, buf, peek),
        }
    }

    #[cfg(feature = "host-net")]
    fn net_poll(&mut self, handle: u64) -> opencpu_user::NetStatus {
        match &mut self.wisp {
            Some(w) => w.net_poll(handle),
            None => self.net.as_mut().unwrap().net_poll(handle),
        }
    }

    #[cfg(feature = "host-net")]
    fn net_shutdown(&mut self, handle: u64, how: i32) {
        match &mut self.wisp {
            Some(w) => w.net_shutdown(handle, how),
            None => self.net.as_mut().unwrap().net_shutdown(handle, how),
        }
    }

    #[cfg(feature = "host-net")]
    fn net_close(&mut self, handle: u64) {
        match &mut self.wisp {
            Some(w) => w.net_close(handle),
            None => self.net.as_mut().unwrap().net_close(handle),
        }
    }
}

thread_local! {
    /// Whether processes made by this test thread compile every block.
    static JIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs a test with the JIT compiling every block from its first run.
#[cfg(feature = "wasmtime")]
fn with_jit(test: fn()) {
    JIT.set(true);
    test();
}

/// Gives a new process the JIT if the test asked for it.
fn prepare(process: Result<Process, LoadError>) -> Result<Process, LoadError> {
    #[allow(unused_mut)]
    let mut process = process?;
    #[cfg(feature = "wasmtime")]
    if JIT.get() {
        process.set_jit(Box::new(opencpu_user::WasmtimeJit::new().unwrap()));
        process.set_jit_threshold(1);
        // Start over often, to exercise freeing compiled code.
        process.set_jit_limit(300);
    }
    Ok(process)
}

fn load(
    elf: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
) -> Result<Process, LoadError> {
    prepare(Process::load(elf, argv, envp, random))
}

fn load_with_fs(
    fs: Fs,
    cwd: Ino,
    elf: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
) -> Result<Process, LoadError> {
    prepare(Process::load_with_fs(fs, cwd, elf, argv, envp, random))
}

fn read(path: &str) -> Vec<u8> {
    let full = format!("{}/{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&full).unwrap_or_else(|e| panic!("{full}: {e}"))
}

fn run(elf: &[u8], argv: &[&[u8]]) -> (Exit, TestHost) {
    let mut host = TestHost::default();
    let mut process = load(elf, argv, &[b"HOME=/"], [7; 16]).expect("load");
    let exit = process.run(&mut host).expect("interpreter error");
    (exit, host)
}

#[test]
fn argv_and_auxv() {
    argv_and_auxv_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn argv_and_auxv_jit() {
    with_jit(argv_and_auxv_body);
}

fn argv_and_auxv_body() {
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
    hello_world_in_c_with_musl_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn hello_world_in_c_with_musl_jit() {
    with_jit(hello_world_in_c_with_musl_body);
}

fn hello_world_in_c_with_musl_body() {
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
    illegal_instruction_kills_with_sigill_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn illegal_instruction_kills_with_sigill_jit() {
    with_jit(illegal_instruction_kills_with_sigill_body);
}

fn illegal_instruction_kills_with_sigill_body() {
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
    lifter_programs_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn lifter_programs_jit() {
    with_jit(lifter_programs_body);
}

fn lifter_programs_body() {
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
    rejects_non_executables_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn rejects_non_executables_jit() {
    with_jit(rejects_non_executables_body);
}

fn rejects_non_executables_body() {
    use opencpu_user::LoadError;
    let err = |bytes: &[u8]| load(bytes, &[], &[], [0; 16]).err();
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
    interactive_terminal_program_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn interactive_terminal_program_jit() {
    with_jit(interactive_terminal_program_body);
}

fn interactive_terminal_program_body() {
    let mut host = TestHost {
        tty: true,
        ..TestHost::default()
    };
    let elf = read("tests/programs/interact.elf");
    let mut process = load(&elf, &[b"interact"], &[], [7; 16]).unwrap();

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
    ctrl_c_interrupts_a_read_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn ctrl_c_interrupts_a_read_jit() {
    with_jit(ctrl_c_interrupts_a_read_body);
}

fn ctrl_c_interrupts_a_read_body() {
    let mut host = TestHost {
        tty: true,
        ..TestHost::default()
    };
    let elf = read("tests/programs/interact.elf");
    let mut process = load(&elf, &[b"interact"], &[], [7; 16]).unwrap();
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
    // As on Linux: the echo is `^C`, and nothing prints a newline.
    assert!(host.stdout.ends_with(b"name? An^C"));
}

#[test]
fn piped_stdin_is_not_a_terminal() {
    piped_stdin_is_not_a_terminal_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn piped_stdin_is_not_a_terminal_jit() {
    with_jit(piped_stdin_is_not_a_terminal_body);
}

fn piped_stdin_is_not_a_terminal_body() {
    // No terminal: no echo, no line discipline, and stdin is empty.
    let (exit, host) = run(&read("tests/programs/interact.elf"), &[b"interact"]);
    assert_eq!(exit, Exit::Code(1));
    assert_eq!(host.stdout, b"name? \nno input\n");
}

#[test]
fn file_system_matches_linux() {
    file_system_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn file_system_matches_linux_jit() {
    with_jit(file_system_matches_linux_body);
}

fn file_system_matches_linux_body() {
    // fstest works in its current directory; under qemu it ran in an empty
    // temporary directory, here it runs in /tmp.
    let fs = Fs::new();
    let tmp = fs.lookup(ROOT, b"/tmp", true).unwrap();
    let elf = read("tests/programs/fstest.elf");
    let mut process = load_with_fs(fs, tmp, &elf, &[b"fstest"], &[], [7; 16]).unwrap();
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

/// A TCP and UDP echo server on this machine's loopback, as
/// `programs/echo-server.py` is for qemu: its port, and a port nothing
/// listens on.
#[cfg(feature = "host-net")]
fn echo_server() -> (u16, u16) {
    use std::io::{Read, Write};
    use std::net::{TcpListener, UdpSocket};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let udp = UdpSocket::bind(("127.0.0.1", port)).unwrap();
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let mut conn = conn.unwrap();
            std::thread::spawn(move || {
                let mut buf = vec![0; 65536];
                while let Ok(n) = conn.read(&mut buf)
                    && n > 0
                {
                    if conn.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    std::thread::spawn(move || {
        let mut buf = vec![0; 65536];
        while let Ok((n, from)) = udp.recv_from(&mut buf) {
            let _ = udp.send_to(&buf[..n], from);
        }
    });
    (port, closed)
}

#[cfg(feature = "host-net")]
#[test]
fn network_matches_linux() {
    network_matches_linux_body();
}

#[cfg(all(feature = "host-net", feature = "wasmtime"))]
#[test]
fn network_matches_linux_jit() {
    with_jit(network_matches_linux_body);
}

/// nettest reaches an echo server on this machine through 10.0.2.2, as
/// qemu's user-mode network names the host.
#[cfg(feature = "host-net")]
fn network_matches_linux_body() {
    let (port, closed) = echo_server();
    let (port, closed) = (port.to_string(), closed.to_string());
    let elf = read("tests/programs/nettest.elf");
    let argv: [&[u8]; 4] = [b"nettest", b"10.0.2.2", port.as_bytes(), closed.as_bytes()];
    let mut process = load(&elf, &argv, &[], [7; 16]).unwrap();
    let mut host = TestHost {
        net: Some(opencpu_user::HostNet::with_resolver(None)),
        ..TestHost::default()
    };
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/nettest.out"))
    );
    let status = String::from_utf8(read("tests/programs/nettest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

/// A Wisp proxy for the tests, without the WebSocket: frames pass
/// directly, and its connections are this machine's (`HostNet`). It speaks
/// version 2 with stream open confirmation, UDP and OpenCPU's half-close.
#[cfg(feature = "host-net")]
#[derive(Default)]
struct WispServer {
    net: opencpu_user::HostNet,
    streams: std::collections::HashMap<u32, Served>,
    out: Vec<Vec<u8>>,
}

#[cfg(feature = "host-net")]
struct Served {
    handle: u64,
    udp: Option<std::net::SocketAddr>,
    open: bool,
    /// Data from the client not yet written, and whether it ended.
    pending: VecDeque<u8>,
    fin: bool,
    shut: bool,
    received: u32,
    eof_sent: bool,
}

#[cfg(feature = "host-net")]
const WISP_BUFFER: u32 = 16;

#[cfg(feature = "host-net")]
fn wisp_frame(kind: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![kind];
    f.extend(id.to_le_bytes());
    f.extend(payload);
    f
}

#[cfg(feature = "host-net")]
impl WispServer {
    /// The WebSocket opened: the server speaks first.
    fn greet(&mut self) {
        let mut info = vec![2, 0];
        for ext in [0x01, 0x05, 0xf0] {
            info.push(ext);
            info.extend(0u32.to_le_bytes());
        }
        self.out.push(wisp_frame(0x05, 0, &info));
    }

    fn receive(&mut self, frame: &[u8]) {
        let (kind, id, payload) = (
            frame[0],
            u32::from_le_bytes(frame[1..5].try_into().unwrap()),
            &frame[5..],
        );
        match kind {
            0x05 => {
                self.out
                    .push(wisp_frame(0x03, 0, &WISP_BUFFER.to_le_bytes()));
            }
            0x01 => {
                let port = u16::from_le_bytes([payload[1], payload[2]]);
                let ip: std::net::IpAddr =
                    std::str::from_utf8(&payload[3..]).unwrap().parse().unwrap();
                let addr = std::net::SocketAddr::new(ip, port);
                let (handle, udp) = if payload[0] == 0x02 {
                    (self.net.udp_open().unwrap(), Some(addr))
                } else {
                    (self.net.tcp_connect(addr).unwrap(), None)
                };
                self.streams.insert(
                    id,
                    Served {
                        handle,
                        udp,
                        open: udp.is_some(),
                        pending: VecDeque::new(),
                        fin: false,
                        shut: false,
                        received: 0,
                        eof_sent: false,
                    },
                );
            }
            0x02 => {
                let Some(s) = self.streams.get_mut(&id) else {
                    return;
                };
                if let Some(to) = s.udp {
                    self.net.net_send(s.handle, payload, Some(to));
                } else if payload.is_empty() {
                    s.fin = true;
                } else {
                    s.pending.extend(payload);
                    s.received += 1;
                }
            }
            0x04 => {
                if let Some(s) = self.streams.remove(&id) {
                    self.net.net_close(s.handle);
                }
            }
            _ => {}
        }
    }

    /// Moves data between the streams and their connections.
    fn pump(&mut self) {
        let mut buf = vec![0u8; 65536];
        let mut gone = Vec::new();
        for (&id, s) in self.streams.iter_mut() {
            if let Some(from) = s.udp {
                while let (n, Some(_)) = self.net.net_recv(s.handle, &mut buf, false)
                    && n >= 0
                {
                    let _ = from;
                    self.out.push(wisp_frame(0x02, id, &buf[..n as usize]));
                }
                continue;
            }
            let status = self.net.net_poll(s.handle);
            if !s.open {
                if status.error != 0 {
                    let reason = if status.error == -111 { 0x44 } else { 0x03 };
                    self.out.push(wisp_frame(0x04, id, &[reason]));
                    gone.push(id);
                } else if status.connected {
                    s.open = true;
                    self.out
                        .push(wisp_frame(0x03, id, &WISP_BUFFER.to_le_bytes()));
                }
                continue;
            }
            while !s.pending.is_empty() {
                let chunk: Vec<u8> = s.pending.iter().copied().collect();
                let n = self.net.net_send(s.handle, &chunk, None);
                if n <= 0 {
                    break;
                }
                s.pending.drain(..n as usize);
            }
            if s.pending.is_empty() {
                if s.received > 0 {
                    s.received = 0;
                    self.out
                        .push(wisp_frame(0x03, id, &WISP_BUFFER.to_le_bytes()));
                }
                if s.fin && !s.shut {
                    s.shut = true;
                    self.net.net_shutdown(s.handle, 1);
                }
            }
            while !s.eof_sent {
                let (n, _) = self.net.net_recv(s.handle, &mut buf, false);
                if n > 0 {
                    self.out.push(wisp_frame(0x02, id, &buf[..n as usize]));
                } else if n == 0 {
                    s.eof_sent = true;
                    self.out.push(wisp_frame(0x02, id, &[]));
                } else {
                    if n != -11 {
                        self.out.push(wisp_frame(0x04, id, &[0x03]));
                        gone.push(id);
                    }
                    break;
                }
            }
        }
        for id in gone {
            if let Some(s) = self.streams.remove(&id) {
                self.net.net_close(s.handle);
            }
        }
    }
}

#[cfg(feature = "host-net")]
#[test]
fn network_through_wisp_matches_linux() {
    network_through_wisp_matches_linux_body();
}

#[cfg(all(feature = "host-net", feature = "wasmtime"))]
#[test]
fn network_through_wisp_matches_linux_jit() {
    with_jit(network_through_wisp_matches_linux_body);
}

/// nettest again, through a Wisp proxy as in the browser: the same output.
#[cfg(feature = "host-net")]
fn network_through_wisp_matches_linux_body() {
    let (port, closed) = echo_server();
    let (port, closed) = (port.to_string(), closed.to_string());
    let elf = read("tests/programs/nettest.elf");
    let argv: [&[u8]; 4] = [b"nettest", b"10.0.2.2", port.as_bytes(), closed.as_bytes()];
    let mut process = load(&elf, &argv, &[], [7; 16]).unwrap();
    let mut host = TestHost {
        wisp: Some(opencpu_user::WispNet::new()),
        ..TestHost::default()
    };
    let mut server = WispServer::default();
    let exit = loop {
        let status = process.step(&mut host, 10_000).unwrap();
        if let StepStatus::Exited(exit) = status {
            break exit;
        }
        let wisp = host.wisp.as_mut().unwrap();
        if wisp.wants_link() {
            wisp.link_opened();
            server.greet();
        }
        for _ in 0..2 {
            for frame in wisp.take_frames() {
                server.receive(&frame);
            }
            server.pump();
            for frame in server.out.drain(..) {
                wisp.receive(&frame);
            }
        }
        if status == StepStatus::Blocked {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    };
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/nettest.out"))
    );
    let status = String::from_utf8(read("tests/programs/nettest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

#[test]
fn sockets_match_linux() {
    sockets_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn sockets_match_linux_jit() {
    with_jit(sockets_match_linux_body);
}

fn sockets_match_linux_body() {
    // socktest binds paths in its current directory: an empty one under
    // qemu, /tmp here.
    let fs = Fs::new();
    let tmp = fs.lookup(ROOT, b"/tmp", true).unwrap();
    let elf = read("tests/programs/socktest.elf");
    let mut process = load_with_fs(fs, tmp, &elf, &[b"socktest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/socktest.out"))
    );
    let status = String::from_utf8(read("tests/programs/socktest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

#[test]
fn memory_matches_linux() {
    memory_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn memory_matches_linux_jit() {
    with_jit(memory_matches_linux_body);
}

fn memory_matches_linux_body() {
    let elf = read("tests/programs/memtest.elf");
    let mut process = load(&elf, &[b"memtest"], &[], [7; 16]).unwrap();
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
    threads_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn threads_match_linux_jit() {
    with_jit(threads_match_linux_body);
}

fn threads_match_linux_body() {
    let elf = read("tests/programs/threadtest.elf");
    let mut process = load(&elf, &[b"threadtest"], &[], [7; 16]).unwrap();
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
    events_and_timers_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn events_and_timers_match_linux_jit() {
    with_jit(events_and_timers_match_linux_body);
}

fn events_and_timers_match_linux_body() {
    let elf = read("tests/programs/evtest.elf");
    let mut process = load(&elf, &[b"evtest"], &[], [7; 16]).unwrap();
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
    signals_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn signals_match_linux_jit() {
    with_jit(signals_match_linux_body);
}

fn signals_match_linux_body() {
    let elf = read("tests/programs/sigtest.elf");
    let mut process = load(&elf, &[b"sigtest"], &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/sigtest.out"))
    );
    let status = String::from_utf8(read("tests/programs/sigtest.status")).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
}

/// Runs `name` (a program of `tests/programs`) with `args`, in an empty
/// directory (`/tmp`) when `in_tmp`, as the default user, and checks its
/// output and status against qemu's.
fn matches_qemu(name: &str, args: &[&[u8]], in_tmp: bool) -> (Process, TestHost) {
    let elf = read(&format!("tests/programs/{name}.elf"));
    let fs = Fs::new();
    let cwd = if in_tmp {
        fs.lookup(ROOT, b"/tmp", true).unwrap()
    } else {
        ROOT
    };
    let path = format!("/tmp/{name}.elf");
    let mut argv: Vec<&[u8]> = vec![path.as_bytes()];
    argv.extend_from_slice(args);
    let mut process = load_with_fs(fs, cwd, &elf, &argv, &[], [7; 16]).unwrap();
    let mut host = TestHost::default();
    let exit = process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read(&format!("tests/programs/{name}.out")))
    );
    let status = String::from_utf8(read(&format!("tests/programs/{name}.status"))).unwrap();
    assert_eq!(exit.status().to_string(), status.trim());
    (process, host)
}

#[test]
fn resources_match_linux() {
    resources_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn resources_match_linux_jit() {
    with_jit(resources_match_linux_body);
}

fn resources_match_linux_body() {
    matches_qemu("restest", &[], false);
}

#[test]
fn permissions_and_proc_match_linux() {
    permissions_and_proc_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn permissions_and_proc_match_linux_jit() {
    with_jit(permissions_and_proc_match_linux_body);
}

fn permissions_and_proc_match_linux_body() {
    let (process, _) = matches_qemu("permtest", &[b"one", b"two words"], true);
    let tmp = process.fs().lookup(ROOT, b"/tmp", true).unwrap();
    assert!(process.fs().list(tmp).unwrap().is_empty());
}

#[test]
fn file_io_matches_linux() {
    file_io_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn file_io_matches_linux_jit() {
    with_jit(file_io_matches_linux_body);
}

fn file_io_matches_linux_body() {
    let (process, _) = matches_qemu("iotest", &[b"one", b"two words"], true);
    let tmp = process.fs().lookup(ROOT, b"/tmp", true).unwrap();
    assert!(process.fs().list(tmp).unwrap().is_empty());
}

#[test]
fn job_control_matches_linux() {
    job_control_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn job_control_matches_linux_jit() {
    with_jit(job_control_matches_linux_body);
}

fn job_control_matches_linux_body() {
    let (process, _) = matches_qemu("jobtest", &[], false);
    assert_eq!(process.process_count(), 1);
}

#[test]
fn processes_pipes_and_signals_match_linux() {
    processes_pipes_and_signals_match_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn processes_pipes_and_signals_match_linux_jit() {
    with_jit(processes_pipes_and_signals_match_linux_body);
}

fn processes_pipes_and_signals_match_linux_body() {
    // proctest runs itself with execve, by the path in argv[0].
    let elf = read("tests/programs/proctest.elf");
    let mut fs = Fs::new();
    fs.write_file(b"/bin/proctest", &elf, 0o755).unwrap();
    let mut process = load_with_fs(fs, ROOT, &elf, &[b"/bin/proctest"], &[], [7; 16]).unwrap();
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

/// Runs `process` to its end, saving the whole system and going on from
/// a restored copy every `every` blocks. Returns how it exited and how
/// many snapshots were taken (some points cannot be saved: an open
/// socket).
fn run_through_snapshots(mut process: Process, host: &mut TestHost, every: u64) -> (Exit, usize) {
    let mut taken = 0;
    loop {
        if let StepStatus::Exited(exit) = process.step(host, every).unwrap() {
            return (exit, taken);
        }
        match process.snapshot(host, b"note") {
            Ok(bytes) => {
                let (restored, note) = Process::restore(&bytes, host).unwrap();
                assert_eq!(note, b"note");
                process = prepare(Ok(restored)).unwrap();
                taken += 1;
            }
            Err(opencpu_user::SnapshotError::Unsupported(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
}

#[test]
fn snapshots_resume_where_they_were_saved() {
    snapshots_resume_where_they_were_saved_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn snapshots_resume_where_they_were_saved_jit() {
    with_jit(snapshots_resume_where_they_were_saved_body);
}

/// The test programs, saved and restored every few hundred blocks, print
/// what they print when run in the same slices without snapshots, which
/// is what qemu printed: processes, pipes, threads, signals, timers,
/// `epoll`, memory mappings and files survive the round trip. (In slices
/// this small, proctest's SIGPIPE check races as it may on Linux: its
/// child can write before the parent closes the pipe's read end.)
fn snapshots_resume_where_they_were_saved_body() {
    const EVERY: u64 = 400;
    for name in [
        "fstest",
        "memtest",
        "threadtest",
        "evtest",
        "sigtest",
        "proctest",
    ] {
        let elf = read(&format!("tests/programs/{name}.elf"));
        let start = || {
            let mut fs = Fs::new();
            let (cwd, argv0) = match name {
                // As in the tests above.
                "fstest" => (fs.lookup(ROOT, b"/tmp", true).unwrap(), name.to_string()),
                "proctest" => {
                    fs.write_file(b"/bin/proctest", &elf, 0o755).unwrap();
                    (ROOT, "/bin/proctest".to_string())
                }
                _ => (ROOT, name.to_string()),
            };
            load_with_fs(fs, cwd, &elf, &[argv0.as_bytes()], &[], [7; 16]).unwrap()
        };

        let mut plain = start();
        let mut plain_host = TestHost::default();
        let plain_exit = loop {
            if let StepStatus::Exited(exit) = plain.step(&mut plain_host, EVERY).unwrap() {
                break exit;
            }
        };
        let mut host = TestHost::default();
        let (exit, taken) = run_through_snapshots(start(), &mut host, EVERY);
        assert!(taken > 3, "{name}: only {taken} snapshots");
        assert_eq!(
            String::from_utf8_lossy(&host.stdout),
            String::from_utf8_lossy(&plain_host.stdout),
            "{name}"
        );
        assert_eq!(exit, plain_exit, "{name}");
        if name != "proctest" {
            assert_eq!(
                String::from_utf8_lossy(&host.stdout),
                String::from_utf8_lossy(&read(&format!("tests/programs/{name}.out"))),
                "{name}"
            );
        }
        let status = String::from_utf8(read(&format!("tests/programs/{name}.status"))).unwrap();
        assert_eq!(exit.status().to_string(), status.trim(), "{name}");
    }
}

#[test]
fn snapshot_at_a_prompt() {
    snapshot_at_a_prompt_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn snapshot_at_a_prompt_jit() {
    with_jit(snapshot_at_a_prompt_body);
}

/// The interactive program saved while it waits for a line, and again in
/// raw mode, then restored on another host: the session goes on as in
/// `interactive_terminal_program`.
fn snapshot_at_a_prompt_body() {
    let mut host = TestHost {
        tty: true,
        ..TestHost::default()
    };
    let elf = read("tests/programs/interact.elf");
    let mut process = load(&elf, &[b"interact"], &[], [7; 16]).unwrap();
    assert_eq!(
        step_until_blocked(&mut process, &mut host),
        StepStatus::Blocked
    );
    let screen = host.stdout.clone();
    let saved = process.snapshot(&mut host, &screen).unwrap();
    drop(process);

    // Another host, a minute later.
    let mut host = TestHost {
        tty: true,
        ticks: 60_000,
        ..TestHost::default()
    };
    let (process, screen) = Process::restore(&saved, &mut host).unwrap();
    let mut process = prepare(Ok(process)).unwrap();
    host.stdout = screen;
    host.input.extend(b"Ana\x7fn\r");
    assert_eq!(
        step_until_blocked(&mut process, &mut host),
        StepStatus::Blocked
    );
    let saved = process.snapshot(&mut host, b"").unwrap();
    let (process, _) = Process::restore(&saved, &mut host).unwrap();
    let mut process = prepare(Ok(process)).unwrap();
    host.input.extend(b"abq");
    assert_eq!(
        step_until_blocked(&mut process, &mut host),
        StepStatus::Exited(Exit::Code(0))
    );
    let expected = "terminal 100x30\r\nname? Ana\x08 \x08n\r\nhello, Ann!\r\n\
                    press keys, q to quit\r\nkey 97\r\nkey 98\r\nbye\r\n";
    assert_eq!(String::from_utf8_lossy(&host.stdout), expected);
}

// ---- Images ------------------------------------------------------------

fn zstd_fast(data: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
}

/// An image with the test programs in /bin, a file to change in /etc and
/// an empty /tmp, its bytes, and the image opened from its index alone.
fn programs_image() -> (std::rc::Rc<Vec<u8>>, opencpu_user::Image) {
    let mut fs = Fs::empty();
    for name in ["fstest", "proctest", "threadtest", "evtest"] {
        let elf = read(&format!("tests/programs/{name}.elf"));
        fs.write_file(format!("bin/{name}").as_bytes(), &elf, 0o755)
            .unwrap();
    }
    fs.write_file(b"etc/motd", b"welcome\n", 0o644).unwrap();
    fs.mkdir_all(b"tmp", 0o1777).unwrap();
    let bytes = opencpu_user::Image::build(&fs, zstd_fast).unwrap();
    let end = opencpu_user::Image::index_end(&bytes).unwrap();
    let image = opencpu_user::Image::open(&bytes[..end]).unwrap();
    (std::rc::Rc::new(bytes), image)
}

/// Starts `/bin/NAME` of a mounted image, reading it in first as a host
/// would: asking, then waiting for the pieces.
fn start_from_image(mut fs: Fs, host: &mut TestHost, name: &str, cwd: &[u8]) -> Process {
    let path = format!("/bin/{name}");
    let mut tries = 0;
    while !fs.prepare_program(ROOT, path.as_bytes(), host) {
        tries += 1;
        assert!(tries < 5, "{name} never arrived");
    }
    let elf = fs.read_file(path.as_bytes()).unwrap().to_vec();
    let cwd = fs.lookup(ROOT, cwd, true).unwrap();
    load_with_fs(fs, cwd, &elf, &[path.as_bytes()], &[], [7; 16]).unwrap()
}

#[test]
fn programs_run_from_an_image() {
    programs_run_from_an_image_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn programs_run_from_an_image_jit() {
    with_jit(programs_run_from_an_image_body);
}

/// The test programs, started from an image whose every piece arrives
/// only on the second request (each `open` and `execve` waits once),
/// print what qemu printed.
fn programs_run_from_an_image_body() {
    let (bytes, image) = programs_image();
    for name in ["fstest", "proctest", "threadtest", "evtest"] {
        let mut host = TestHost {
            image: Some(bytes.clone()),
            ..TestHost::default()
        };
        let cwd: &[u8] = if name == "fstest" { b"/tmp" } else { b"/" };
        let mut process = start_from_image(image.mount(), &mut host, name, cwd);
        let exit = process.run(&mut host).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&host.stdout),
            String::from_utf8_lossy(&read(&format!("tests/programs/{name}.out"))),
            "{name}"
        );
        let status = String::from_utf8(read(&format!("tests/programs/{name}.status"))).unwrap();
        assert_eq!(exit.status().to_string(), status.trim(), "{name}");
    }
}

#[test]
fn snapshots_over_an_image() {
    snapshots_over_an_image_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn snapshots_over_an_image_jit() {
    with_jit(snapshots_over_an_image_body);
}

/// Snapshots of programs run from an image refer to its files instead of
/// carrying them, need it back to restore (waiting for the pieces the
/// restored system has mapped or open), and go on as a run without
/// snapshots does.
fn snapshots_over_an_image_body() {
    const EVERY: u64 = 400;
    let (bytes, image) = programs_image();
    for name in ["fstest", "proctest"] {
        let cwd: &[u8] = if name == "fstest" { b"/tmp" } else { b"/" };
        let mut plain_host = TestHost {
            image: Some(bytes.clone()),
            ..TestHost::default()
        };
        let mut plain = start_from_image(image.mount(), &mut plain_host, name, cwd);
        let plain_exit = loop {
            if let StepStatus::Exited(exit) = plain.step(&mut plain_host, EVERY).unwrap() {
                break exit;
            }
        };

        let mut host = TestHost {
            image: Some(bytes.clone()),
            ..TestHost::default()
        };
        let mut process = start_from_image(image.mount(), &mut host, name, cwd);
        let mut taken = 0;
        let exit = loop {
            if let StepStatus::Exited(exit) = process.step(&mut host, EVERY).unwrap() {
                break exit;
            }
            let saved = match process.snapshot(&mut host, b"") {
                Ok(saved) => saved,
                Err(opencpu_user::SnapshotError::Unsupported(_)) => continue,
                Err(e) => panic!("{e}"),
            };
            let id = opencpu_user::snapshot_image(&saved).unwrap();
            assert_eq!(id, Some(image.id_hex()));
            assert!(matches!(
                Process::restore(&saved, &mut host),
                Err(opencpu_user::SnapshotError::NeedsImage(_))
            ));
            // Another host, which has fetched nothing yet.
            let mut fresh = TestHost {
                image: Some(bytes.clone()),
                ..TestHost::default()
            };
            let mut tries = 0;
            let restored = loop {
                match Process::restore_with_image(&saved, Some(&image), &mut fresh) {
                    Ok((p, _)) => break p,
                    Err(opencpu_user::SnapshotError::Pending) => tries += 1,
                    Err(e) => panic!("{name}: {e}"),
                }
                assert!(tries < 5, "{name}: pieces never arrived");
            };
            host.asked.extend(fresh.asked);
            process = prepare(Ok(restored)).unwrap();
            taken += 1;
            if taken == 1 {
                // Files of the image the program has not read are not in
                // the snapshot.
                // (A piece of evtest that the running program does not
                // share: both link the same C library.)
                let other = read("tests/programs/evtest.elf");
                let mine = read(&format!("tests/programs/{name}.elf"));
                let piece = (0..other.len() - 64)
                    .step_by(64)
                    .map(|at| &other[at..at + 64])
                    .find(|p| p.iter().any(|&b| b != 0) && !mine.windows(64).any(|w| w == *p))
                    .unwrap();
                assert!(
                    !saved.windows(piece.len()).any(|w| w == piece),
                    "{name}: evtest's bytes are in the snapshot"
                );
            }
        };
        assert!(taken > 3, "{name}: only {taken} snapshots");
        assert_eq!(
            String::from_utf8_lossy(&host.stdout),
            String::from_utf8_lossy(&plain_host.stdout),
            "{name}"
        );
        assert_eq!(exit, plain_exit, "{name}");
    }
}

/// A tree saved over an image holds what changed, and comes back with
/// it: new and rewritten files, removals and renames, the rest still read
/// from the image when opened.
#[test]
fn saved_files_keep_changes() {
    let (bytes, image) = programs_image();
    let mut host = TestHost {
        image: Some(bytes),
        ..TestHost::default()
    };
    let fs = image.mount();
    let untouched = fs.save_files();
    assert!(
        untouched.len() < 4096,
        "an unchanged tree is only names: {} bytes",
        untouched.len()
    );

    // fstest changes the tree in /tmp; then a few changes by hand.
    let mut process = start_from_image(fs, &mut host, "fstest", b"/tmp");
    process.run(&mut host).unwrap();
    let mut fs = process.fs().clone();
    let before = fs.generation();
    fs.write_file(b"/etc/motd", b"changed\n", 0o600).unwrap();
    fs.write_file(b"/home/notes.txt", b"mine\n", 0o644).unwrap();
    let bin = fs.lookup(ROOT, b"/bin", true).unwrap();
    fs.unlink(bin, b"evtest", false).unwrap();
    fs.rename(bin, b"threadtest", bin, b"renamed", false)
        .unwrap();
    assert!(fs.generation() > before);
    let saved = fs.save_files();
    assert!(saved.len() < 4096, "{} bytes", saved.len());

    assert!(matches!(
        Fs::load_files(&saved, None),
        Err(opencpu_user::SnapshotError::NeedsImage(_))
    ));
    let back = Fs::load_files(&saved, Some(&image)).unwrap();
    assert_eq!(back.read_file(b"/etc/motd").unwrap(), b"changed\n");
    assert_eq!(back.read_file(b"/home/notes.txt").unwrap(), b"mine\n");
    assert!(back.lookup(ROOT, b"/bin/evtest", true).is_err());
    assert!(back.lookup(ROOT, b"/bin/threadtest", true).is_err());
    host.stdout.clear();
    let mut process = start_from_image(back.clone(), &mut host, "renamed", b"/");
    process.run(&mut host).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        String::from_utf8_lossy(&read("tests/programs/threadtest.out"))
    );
    // What fstest left in /tmp is there too.
    assert_eq!(
        back.list(back.lookup(ROOT, b"/tmp", true).unwrap())
            .unwrap(),
        fs.list(fs.lookup(ROOT, b"/tmp", true).unwrap()).unwrap()
    );
}
