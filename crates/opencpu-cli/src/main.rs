//! `opencpu`: runs RISC-V Linux programs on this machine through OpenCPU.
//!
//! ```text
//! opencpu run [--strace] PROGRAM [ARGS...]
//! ```

use std::collections::hash_map::RandomState;
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, Hasher};
use std::io::{IsTerminal, Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod publish;

use opencpu_interp::InterpError;
use opencpu_user::{
    Exit, Fs, Host, HostNet, IMAGE_HEADER_LEN, Image, NetStatus, Process, ROOT, SnapshotError,
    StepStatus, WOULD_BLOCK,
};
use publish::{Publisher, Spec};

const USAGE: &str = "\
Usage: opencpu run [OPTIONS] PROGRAM [ARGS...]
       opencpu run [OPTIONS] --snapshot FILE
       opencpu snapshot [OPTIONS] -o FILE PROGRAM [ARGS...]
       opencpu image -o FILE.img ARCHIVE.tar

Runs a RISC-V 64-bit Linux executable (RV64GC) through the OpenCPU
translator: blocks are interpreted, and hot ones compiled to WebAssembly
and run by wasmtime. The program sees an in-memory file system with
/dev, /tmp, /home, /etc and /proc, plus the contents of --image if given.
A dynamically linked program needs its loader and libraries in the image.

The program reaches the network through this machine's: 10.0.2.2 is this
machine (its loopback), and DNS queries to 10.0.2.3 go to the resolver in
/etc/resolv.conf, as in qemu's user-mode network. --publish lets this
machine reach the program's servers.

Options:
  --image FILE      fill the file system from a tar archive, or from an
                    image made by `opencpu image` (files are read from it
                    only when a program needs them); PROGRAM may then be a
                    path inside it (/bin/busybox)
  --cwd DIR         start in DIR of the guest file system (default /)
  -p, --publish [ADDR:]PORT:GUEST_PORT
                    listen on PORT of this machine (127.0.0.1 unless ADDR
                    says otherwise) and pass each connection to the guest
                    server on GUEST_PORT (listening on 127.0.0.1 or on every
                    address); PORT alone uses the same port in the guest
  --strace          print every system call the program makes to stderr
  --stats           print instructions run, blocks and speed at exit
  --no-jit          interpret every block (no compilation)
  --jit-threshold N compile a block after it ran N times
  -e, --env KEY=VALUE
                    set a variable of the program's environment
  --snapshot FILE   go on from a snapshot instead of starting a program
  -h, --help        print this help

`opencpu snapshot` runs PROGRAM on a virtual terminal (80x24) until it
waits for the keyboard (a shell or Python at its prompt), then saves the
whole system to FILE (-o) and exits; `run --snapshot` starts there, in
milliseconds. --type KEYS types KEYS first (\\n for Enter), so the snapshot
can be taken after commands (imports, say). Open sockets cannot be saved.
A snapshot is meant to be shared, so its program does not get this
machine's environment, only PATH, HOME=/root, TERM=xterm-256color,
LANG=C.UTF-8 and the -e variables. Over an image, the snapshot holds
only what the program changed and its memory; restoring it needs the same
--image.

`opencpu image` turns a tar archive into an image: the tree in an index
read at once, and the files' contents in compressed chunks read when
needed (by a browser, with HTTP range requests).
  -V, --version";

/// While alive, the real terminal is in raw mode: keystrokes reach the
/// guest unprocessed (its own line discipline handles editing, echo and
/// Ctrl-C) and output is not translated. Dropping it restores the terminal.
#[cfg(unix)]
struct RawTerminal {
    saved: libc::termios,
}

#[cfg(unix)]
impl RawTerminal {
    /// Puts stdin's terminal in raw mode, or `None` if stdin is not one.
    fn enable() -> Option<RawTerminal> {
        if !std::io::stdin().is_terminal() {
            return None;
        }
        // SAFETY: tcgetattr/tcsetattr on fd 0 with a properly sized struct.
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return None;
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(0, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(RawTerminal { saved })
        }
    }
}

#[cfg(unix)]
impl Drop for RawTerminal {
    fn drop(&mut self) {
        // SAFETY: restores the settings read in `enable`.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.saved);
        }
    }
}

/// The terminal size of stdout as (rows, columns).
#[cfg(unix)]
fn terminal_size() -> Option<(u16, u16)> {
    // SAFETY: TIOCGWINSZ fills a winsize struct.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        (libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0)
            .then_some((ws.ws_row, ws.ws_col))
    }
}

#[cfg(not(unix))]
fn terminal_size() -> Option<(u16, u16)> {
    None
}

/// Waits up to `timeout_ms` (-1: forever) for input on stdin.
#[cfg(unix)]
fn stdin_ready(timeout_ms: i32) -> bool {
    let mut fd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: polls one valid pollfd.
    unsafe { libc::poll(&mut fd, 1, timeout_ms) > 0 }
}

#[cfg(not(unix))]
fn stdin_ready(timeout_ms: i32) -> bool {
    if timeout_ms > 0 {
        std::thread::sleep(Duration::from_millis(timeout_ms as u64));
    }
    true
}

/// Waits up to `timeout_ms` (-1: forever) for input on stdin (if `stdin`)
/// or for the network's sockets: data to read, or room to write where a
/// write found none.
#[cfg(unix)]
fn wait_input(stdin: bool, net: &[(i32, bool)], timeout_ms: i32) {
    let mut fds: Vec<libc::pollfd> = net
        .iter()
        .map(|&(fd, write)| libc::pollfd {
            fd,
            events: libc::POLLIN | if write { libc::POLLOUT } else { 0 },
            revents: 0,
        })
        .collect();
    if stdin {
        fds.push(libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    if fds.is_empty() {
        if timeout_ms > 0 {
            std::thread::sleep(Duration::from_millis(timeout_ms as u64));
        }
        return;
    }
    // SAFETY: polls `fds.len()` valid pollfds.
    unsafe {
        libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms);
    }
}

#[cfg(not(unix))]
fn wait_input(_stdin: bool, _net: &[(i32, bool)], timeout_ms: i32) {
    // No way to wait on sockets here: look again soon.
    let ms = if timeout_ms < 0 {
        10
    } else {
        timeout_ms.min(10)
    };
    std::thread::sleep(Duration::from_millis(ms as u64));
}

/// Runs the guest; while every process waits, sleeps until there is input,
/// network traffic or a guest timer expires.
fn run(
    process: &mut Process,
    host: &mut LocalHost,
    published: &mut Publisher,
) -> Result<Exit, InterpError> {
    loop {
        let status = process.step(host, 100_000)?;
        let moved = published.pump(process);
        match status {
            StepStatus::Exited(exit) => return Ok(exit),
            StepStatus::Running => {}
            StepStatus::Blocked if moved => {}
            StepStatus::Blocked => {
                #[cfg(unix)]
                let net = [host.net.fds(), published.fds()].concat();
                #[cfg(not(unix))]
                let net: Vec<(i32, bool)> = Vec::new();
                let mut timeout = match process.timer_deadline() {
                    Some(deadline) => {
                        let now = host.start.elapsed().as_nanos() as i128;
                        ((deadline - now).max(0) / 1_000_000 + 1).min(i128::from(i32::MAX)) as i32
                    }
                    None if host.interactive || !net.is_empty() => -1,
                    // Waiting on each other with no timer: let the guest spin.
                    None => 0,
                };
                if host.net.connecting() {
                    // A helper thread opens connections: look again soon.
                    timeout = if timeout < 0 { 10 } else { timeout.min(10) };
                }
                wait_input(host.interactive, &net, timeout);
            }
        }
    }
}

/// The real terminal, clock and randomness of this machine.
struct LocalHost {
    strace: bool,
    /// The terminal is in raw mode: `\n` alone does not return the cursor.
    raw: bool,
    /// stdin is a terminal: reads return `WOULD_BLOCK` instead of waiting,
    /// so keystrokes are seen (Ctrl-C) while the guest is busy.
    interactive: bool,
    start: Instant,
    random: RandomState,
    random_counter: u64,
    net: HostNet,
    /// `opencpu snapshot`: the program's terminal is a virtual one.
    recording: Option<Recording>,
    /// The image file the file system was mounted from.
    image: Option<std::fs::File>,
    /// Bytes and pieces read from it, for --stats.
    image_read: (u64, u64),
}

/// The virtual terminal of `opencpu snapshot`: keystrokes to type, and
/// what the program showed (kept with the snapshot, shown again when it is
/// restored).
struct Recording {
    /// What the program can read now.
    keys: std::collections::VecDeque<u8>,
    /// Lines still to type, each when the program waits for input, as a
    /// person would at a prompt.
    lines: std::collections::VecDeque<Vec<u8>>,
    screen: Vec<u8>,
}

impl Host for LocalHost {
    fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        if let Some(r) = &mut self.recording
            && (fd == 1 || fd == 2)
        {
            r.screen.extend_from_slice(data);
        }
        let result = match fd {
            1 => std::io::stdout()
                .write_all(data)
                .and_then(|()| std::io::stdout().flush()),
            2 => std::io::stderr().write_all(data),
            _ => return -9, // EBADF
        };
        match result {
            Ok(()) => data.len() as i64,
            Err(_) => -5, // EIO
        }
    }

    fn read(&mut self, fd: i32, buf: &mut [u8]) -> i64 {
        if fd != 0 {
            return -9;
        }
        if let Some(r) = &mut self.recording {
            if r.keys.is_empty() {
                return WOULD_BLOCK;
            }
            let n = buf.len().min(r.keys.len());
            for (dst, src) in buf.iter_mut().zip(r.keys.drain(..n)) {
                *dst = src;
            }
            return n as i64;
        }
        if self.interactive && !stdin_ready(0) {
            return WOULD_BLOCK;
        }
        match std::io::stdin().read(buf) {
            Ok(n) => n as i64,
            Err(_) => -5,
        }
    }

    fn is_tty(&mut self, fd: i32) -> bool {
        if self.recording.is_some() {
            return (0..=2).contains(&fd);
        }
        match fd {
            0 => std::io::stdin().is_terminal(),
            1 => std::io::stdout().is_terminal(),
            2 => std::io::stderr().is_terminal(),
            _ => false,
        }
    }

    fn window_size(&mut self) -> (u16, u16) {
        if self.recording.is_some() {
            return (24, 80);
        }
        terminal_size().unwrap_or((24, 80))
    }

    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)> {
        let duration = match clock_id {
            // CLOCK_REALTIME, CLOCK_REALTIME_COARSE
            0 | 5 => SystemTime::now().duration_since(UNIX_EPOCH).ok()?,
            // MONOTONIC, PROCESS/THREAD_CPUTIME, MONOTONIC_RAW/COARSE, BOOTTIME
            1..=4 | 6 | 7 => self.start.elapsed(),
            _ => return None,
        };
        Some((
            duration.as_secs() as i64,
            i64::from(duration.subsec_nanos()),
        ))
    }

    fn random(&mut self, buf: &mut [u8]) {
        // Randomly keyed hashes of a counter: unpredictable enough for seeds,
        // with no dependency on an OS random source.
        for chunk in buf.chunks_mut(8) {
            let mut h = self.random.build_hasher();
            h.write_u64(self.random_counter);
            self.random_counter += 1;
            let bytes = h.finish().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }

    fn image_read(&mut self, offset: u64, len: u32) -> Option<Vec<u8>> {
        use std::io::{Seek, SeekFrom};
        let file = self.image.as_mut()?;
        let mut buf = vec![0; len as usize];
        let ok = file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| file.read_exact(&mut buf));
        self.image_read.0 += u64::from(len);
        self.image_read.1 += 1;
        // A short piece is an I/O error for the guest, not a wait.
        Some(if ok.is_ok() { buf } else { Vec::new() })
    }

    fn tcp_connect(&mut self, addr: SocketAddr) -> Result<u64, i64> {
        self.net.tcp_connect(addr)
    }

    fn udp_open(&mut self) -> Result<u64, i64> {
        self.net.udp_open()
    }

    fn net_send(&mut self, handle: u64, data: &[u8], to: Option<SocketAddr>) -> i64 {
        self.net.net_send(handle, data, to)
    }

    fn net_recv(&mut self, handle: u64, buf: &mut [u8], peek: bool) -> (i64, Option<SocketAddr>) {
        self.net.net_recv(handle, buf, peek)
    }

    fn net_poll(&mut self, handle: u64) -> NetStatus {
        self.net.net_poll(handle)
    }

    fn net_shutdown(&mut self, handle: u64, how: i32) {
        self.net.net_shutdown(handle, how);
    }

    fn net_close(&mut self, handle: u64) {
        self.net.net_close(handle);
    }

    fn trace_syscall(&mut self, nr: u64, args: [u64; 6], result: i64) {
        if self.strace {
            let name = syscall_name(nr);
            let shown = &args[..arg_count(nr)];
            let args: Vec<String> = shown.iter().map(|a| format!("{a:#x}")).collect();
            let end = if self.raw { "\r\n" } else { "\n" };
            eprint!("[strace] {name}({}) = {result}{end}", args.join(", "));
        }
    }
}

fn syscall_name(nr: u64) -> String {
    let name = match nr {
        17 => "getcwd",
        29 => "ioctl",
        48 => "faccessat",
        56 => "openat",
        57 => "close",
        62 => "lseek",
        63 => "read",
        64 => "write",
        65 => "readv",
        66 => "writev",
        79 => "newfstatat",
        80 => "fstat",
        93 => "exit",
        94 => "exit_group",
        96 => "set_tid_address",
        98 => "futex",
        99 => "set_robust_list",
        113 => "clock_gettime",
        124 => "sched_yield",
        134 => "rt_sigaction",
        135 => "rt_sigprocmask",
        160 => "uname",
        172 => "getpid",
        178 => "gettid",
        214 => "brk",
        215 => "munmap",
        216 => "mremap",
        19 => "eventfd2",
        20 => "epoll_create1",
        21 => "epoll_ctl",
        22 => "epoll_pwait",
        72 => "pselect6",
        74 => "signalfd4",
        85 => "timerfd_create",
        86 => "timerfd_settime",
        87 => "timerfd_gettime",
        102 => "getitimer",
        103 => "setitimer",
        107 => "timer_create",
        108 => "timer_gettime",
        110 => "timer_settime",
        111 => "timer_delete",
        114 => "clock_getres",
        130 => "tkill",
        137 => "rt_sigtimedwait",
        132 => "sigaltstack",
        32 => "flock",
        47 => "fallocate",
        259 => "riscv_flush_icache",
        136 => "rt_sigpending",
        138 => "rt_sigqueueinfo",
        240 => "rt_tgsigqueueinfo",
        198 => "socket",
        199 => "socketpair",
        200 => "bind",
        201 => "listen",
        202 => "accept",
        203 => "connect",
        204 => "getsockname",
        205 => "getpeername",
        208 => "setsockopt",
        211 => "sendmsg",
        212 => "recvmsg",
        242 => "accept4",
        206 => "sendto",
        207 => "recvfrom",
        209 => "getsockopt",
        210 => "shutdown",
        441 => "epoll_pwait2",
        222 => "mmap",
        226 => "mprotect",
        227 => "msync",
        233 => "madvise",
        261 => "prlimit64",
        278 => "getrandom",
        23 => "dup",
        24 => "dup3",
        25 => "fcntl",
        34 => "mkdirat",
        35 => "unlinkat",
        49 => "chdir",
        59 => "pipe2",
        61 => "getdents64",
        67 => "pread64",
        73 => "ppoll",
        78 => "readlinkat",
        101 => "nanosleep",
        115 => "clock_nanosleep",
        123 => "sched_getaffinity",
        129 => "kill",
        131 => "tgkill",
        133 => "rt_sigsuspend",
        139 => "rt_sigreturn",
        154 => "setpgid",
        155 => "getpgid",
        157 => "setsid",
        173 => "getppid",
        174 => "getuid",
        179 => "sysinfo",
        220 => "clone",
        221 => "execve",
        260 => "wait4",
        291 => "statx",
        _ => return format!("syscall_{nr}"),
    };
    name.to_owned()
}

fn arg_count(nr: u64) -> usize {
    match nr {
        93 | 94 | 96 | 160 | 214 | 23 | 49 | 155 | 179 | 133 => 1,
        57 => 1,
        59 | 129 | 154 | 101 | 132 | 136 | 32 => 2,
        138 | 259 => 3,
        240 | 47 => 4,
        24 | 25 | 34 | 35 | 61 | 123 | 131 | 221 => 3,
        67 | 73 | 78 | 115 | 260 => 4,
        220 | 291 => 5,
        139 | 157 | 173 | 174 => 0,
        17 | 113 | 215 | 99 => 2,
        29 | 63 | 64 | 65 | 66 | 62 | 278 | 226 => 3,
        134 | 135 | 261 => 4,
        222 => 6,
        _ => 6,
    }
}

/// Gives the process a JIT on wasmtime, or leaves it interpreting if the
/// engine cannot start.
#[cfg(feature = "jit")]
fn enable_jit(process: &mut Process) {
    match opencpu_user::WasmtimeJit::new() {
        Ok(jit) => process.set_jit(Box::new(jit)),
        Err(e) => eprintln!("opencpu: JIT unavailable ({e}); interpreting"),
    }
}

#[cfg(not(feature = "jit"))]
fn enable_jit(_: &mut Process) {}

/// What --image names: a tar archive, read whole, or an image, of which
/// only the index is read now.
enum Source {
    Tar(Vec<u8>),
    Image(Image, std::fs::File),
}

fn open_source(path: &OsStr) -> Result<Source, String> {
    let name = path.to_string_lossy();
    let mut file = std::fs::File::open(path).map_err(|e| format!("{name}: {e}"))?;
    let mut header = vec![0; IMAGE_HEADER_LEN];
    let n = file.read(&mut header).map_err(|e| format!("{name}: {e}"))?;
    if n == IMAGE_HEADER_LEN && header.starts_with(b"OCPUIMG") {
        let end = Image::index_end(&header).map_err(|e| format!("{name}: {e}"))?;
        let mut start = header;
        start.resize(end, 0);
        file.read_exact(&mut start[IMAGE_HEADER_LEN..])
            .map_err(|e| format!("{name}: {e}"))?;
        let image = Image::open(&start).map_err(|e| format!("{name}: {e}"))?;
        return Ok(Source::Image(image, file));
    }
    std::fs::read(path)
        .map(Source::Tar)
        .map_err(|e| format!("{name}: {e}"))
}

/// Loads PROGRAM (from the image when it is there, else from this
/// machine) with this machine's environment.
fn start_program(
    program: &OsStr,
    mut fs: Fs,
    host: &mut LocalHost,
    cwd: &[u8],
    guest_args: &[OsString],
    env: &[OsString],
    seed: [u8; 16],
) -> Result<Process, ExitCode> {
    let cwd = match fs.lookup(ROOT, cwd, true) {
        Ok(ino) if fs.node(ino).is_dir() => ino,
        _ => {
            eprintln!("opencpu: --cwd: no such directory in the guest");
            return Err(ExitCode::from(2));
        }
    };
    // This machine has the image at hand: nothing waits.
    fs.prepare_program(ROOT, program.as_encoded_bytes(), host);
    // A program in the guest's files (the image's), else on this machine.
    let in_image = fs
        .read_file(program.as_encoded_bytes())
        .ok()
        .map(<[u8]>::to_vec);
    let elf = match in_image.map_or_else(|| std::fs::read(program), Ok) {
        Ok(elf) => elf,
        Err(e) => {
            eprintln!("opencpu: {}: {e}", program.to_string_lossy());
            return Err(ExitCode::from(127));
        }
    };
    let argv_owned: Vec<Vec<u8>> = std::iter::once(program)
        .chain(guest_args.iter().map(OsString::as_os_str))
        .map(|a| a.as_encoded_bytes().to_vec())
        .collect();
    let argv: Vec<&[u8]> = argv_owned.iter().map(Vec::as_slice).collect();
    let envp: Vec<&[u8]> = env.iter().map(|e| e.as_encoded_bytes()).collect();
    Process::load_with_fs(fs, cwd, &elf, &argv, &envp, seed).map_err(|e| {
        eprintln!("opencpu: {}: {e}", program.to_string_lossy());
        ExitCode::from(126)
    })
}

/// `opencpu image -o OUT ARCHIVE.tar`.
fn make_image(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    let (mut output, mut input) = (None, None);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-o" | "--output") => output = args.next(),
            _ if input.is_none() => input = Some(arg),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(output), Some(input)) = (output, input) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let started = Instant::now();
    let mut fs = Fs::empty();
    let archive = match std::fs::read(&input) {
        Ok(archive) => archive,
        Err(e) => {
            eprintln!("opencpu image: {}: {e}", input.to_string_lossy());
            return ExitCode::from(1);
        }
    };
    if let Err(e) = fs.extract_tar(&archive) {
        eprintln!("opencpu image: {}: {e}", input.to_string_lossy());
        return ExitCode::from(1);
    }
    let built = Image::build(&fs, |data| {
        zstd::bulk::compress(data, 19).expect("compressing in memory")
    });
    let bytes = match built {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("opencpu image: {e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = std::fs::write(&output, &bytes) {
        eprintln!("opencpu image: {}: {e}", output.to_string_lossy());
        return ExitCode::from(1);
    }
    let image = Image::open(&bytes).expect("just built");
    let index = Image::index_end(&bytes).expect("just built");
    eprintln!(
        "opencpu image: {} files, {:.1} MB, in {} ({:.1} MB, index {:.0} KB) in {:.1} s\n\
         id {}",
        image.files(),
        image.bytes() as f64 / 1e6,
        output.to_string_lossy(),
        bytes.len() as f64 / 1e6,
        index as f64 / 1e3,
        started.elapsed().as_secs_f64(),
        image.id_hex()
    );
    ExitCode::SUCCESS
}

/// `opencpu snapshot`: runs until the program waits for the keyboard with
/// every typed key read, then saves the system and what its terminal
/// showed.
fn record(process: &mut Process, host: &mut LocalHost, output: &Path) -> ExitCode {
    let started = Instant::now();
    loop {
        match process.step(host, 100_000) {
            Err(e) => {
                eprintln!("opencpu: internal error: {e}");
                return ExitCode::from(70);
            }
            Ok(StepStatus::Exited(exit)) => {
                eprintln!("opencpu snapshot: the program {exit} before waiting for input");
                return ExitCode::from(1);
            }
            Ok(StepStatus::Running) => {}
            Ok(StepStatus::Blocked) => {
                let r = host.recording.as_mut().expect("recording");
                if r.keys.is_empty() && process.waiting_for_input() {
                    match r.lines.pop_front() {
                        Some(line) => {
                            r.keys.extend(line);
                            continue;
                        }
                        None => break,
                    }
                }
                // A timer or the network: look again soon.
                #[cfg(unix)]
                let net = host.net.fds();
                #[cfg(not(unix))]
                let net: Vec<(i32, bool)> = Vec::new();
                wait_input(false, &net, 10);
            }
        }
    }
    let screen = host
        .recording
        .as_ref()
        .map_or(&[][..], |r| &r.screen)
        .to_vec();
    let bytes = match process.snapshot(host, &screen) {
        // Memory compresses well; restoring decompresses on its own.
        Ok(bytes) => zstd::bulk::compress(&bytes, 19).expect("compressing in memory"),
        Err(e) => {
            eprintln!("opencpu snapshot: {e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = std::fs::write(output, &bytes) {
        eprintln!("opencpu snapshot: {}: {e}", output.display());
        return ExitCode::from(1);
    }
    eprintln!(
        "\r\nopencpu: saved {} ({:.1} MB) after {:.1} s",
        output.display(),
        bytes.len() as f64 / 1e6,
        started.elapsed().as_secs_f64()
    );
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mut strace = false;
    let mut stats = false;
    let mut use_jit = cfg!(feature = "jit");
    let mut jit_threshold = None;
    let recording = match args.next().as_deref().and_then(|a| a.to_str()) {
        Some("run") => false,
        Some("snapshot") => true,
        Some("image") => return make_image(args),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("-V" | "--version") => {
            println!("opencpu {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    let mut program = None;
    let mut output = None;
    let mut from_snapshot = None;
    let mut keys = Vec::new();
    let mut env_vars: Vec<OsString> = Vec::new();
    let mut image = None;
    let mut cwd = b"/".to_vec();
    let mut guest_args = Vec::new();
    let mut publish = Vec::new();
    while let Some(arg) = args.next() {
        if program.is_some() {
            guest_args.push(arg);
            continue;
        }
        match arg.to_str() {
            Some("--strace") => strace = true,
            Some("--stats") => stats = true,
            Some("--no-jit") => use_jit = false,
            Some("--jit-threshold") => {
                match args.next().and_then(|v| v.to_str()?.parse::<u32>().ok()) {
                    Some(n) => jit_threshold = Some(n),
                    None => {
                        eprintln!("opencpu: --jit-threshold needs a number");
                        return ExitCode::from(2);
                    }
                }
            }
            Some("-p" | "--publish") => match args.next().and_then(|v| Spec::parse(v.to_str()?)) {
                Some(spec) => publish.push(spec),
                None => {
                    eprintln!(
                        "opencpu: {} needs [ADDR:]PORT:GUEST_PORT",
                        arg.to_string_lossy()
                    );
                    return ExitCode::from(2);
                }
            },
            Some("-e" | "--env") => match args.next() {
                Some(v) if v.as_encoded_bytes().contains(&b'=') => env_vars.push(v),
                _ => {
                    eprintln!("opencpu: {} needs KEY=VALUE", arg.to_string_lossy());
                    return ExitCode::from(2);
                }
            },
            Some("-o" | "--output" | "--snapshot" | "--type") => {
                let Some(value) = args.next() else {
                    eprintln!("opencpu: {} needs a value", arg.to_string_lossy());
                    return ExitCode::from(2);
                };
                match arg.to_str() {
                    Some("--snapshot") => from_snapshot = Some(value),
                    Some("--type") => {
                        keys = value
                            .as_encoded_bytes()
                            .iter()
                            .map(|&b| if b == b'\n' { b'\r' } else { b })
                            .collect();
                        // `\n` written out, as a shell would pass it.
                        keys = String::from_utf8_lossy(&keys)
                            .replace("\\n", "\r")
                            .into_bytes();
                    }
                    _ => output = Some(value),
                }
            }
            Some("--image") | Some("--cwd") => {
                let Some(value) = args.next() else {
                    eprintln!("opencpu: {} needs a value", arg.to_string_lossy());
                    return ExitCode::from(2);
                };
                if arg == "--image" {
                    image = Some(value);
                } else {
                    cwd = value.as_encoded_bytes().to_vec();
                }
            }
            _ => program = Some(arg),
        }
    }
    let mut host = LocalHost {
        strace,
        raw: false,
        interactive: !recording && std::io::stdin().is_terminal(),
        start: Instant::now(),
        random: RandomState::new(),
        random_counter: 0,
        net: HostNet::new(),
        recording: recording.then(|| Recording {
            keys: Default::default(),
            lines: keys
                .split_inclusive(|&b| b == b'\r')
                .map(<[u8]>::to_vec)
                .collect(),
            screen: Vec::new(),
        }),
        image: None,
        image_read: (0, 0),
    };
    let source = match image.as_deref().map(open_source).transpose() {
        Ok(source) => source,
        Err(e) => {
            eprintln!("opencpu: {e}");
            return ExitCode::from(2);
        }
    };
    let (fs, mounted) = match source {
        None => (Fs::new(), None),
        Some(Source::Tar(archive)) => match Fs::from_tar(&archive) {
            Ok(fs) => (fs, None),
            Err(e) => {
                eprintln!(
                    "opencpu: {}: {e}",
                    image.as_deref().unwrap().to_string_lossy()
                );
                return ExitCode::from(2);
            }
        },
        Some(Source::Image(mounted, file)) => {
            host.image = Some(file);
            (mounted.mount(), Some(mounted))
        }
    };

    let (mut process, name) = if let Some(path) = &from_snapshot {
        if recording || program.is_some() {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
        let started = Instant::now();
        let restored = std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|data| {
                // This machine has the image at hand: no restore waits.
                match Process::restore_with_image(&data, mounted.as_ref(), &mut host) {
                    Err(SnapshotError::NeedsImage(id)) => {
                        Err(format!("saved over an image ({id}): give it with --image"))
                    }
                    r => r.map_err(|e| e.to_string()),
                }
            });
        match restored {
            Ok((process, screen)) => {
                if stats {
                    eprintln!(
                        "opencpu: restored in {:.1} ms",
                        started.elapsed().as_secs_f64() * 1e3
                    );
                }
                // What the terminal showed when the snapshot was taken.
                host.write(1, &screen);
                (process, path.to_string_lossy().into_owned())
            }
            Err(e) => {
                eprintln!("opencpu: {}: {e}", path.to_string_lossy());
                return ExitCode::from(2);
            }
        }
    } else {
        let Some(program) = program else {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        };
        let mut seed = [0u8; 16];
        host.random(&mut seed);
        // A snapshot leaves this machine: none of its environment goes in.
        let mut env: Vec<OsString> = if recording {
            [
                "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "HOME=/root",
                "TERM=xterm-256color",
                "LANG=C.UTF-8",
            ]
            .map(OsString::from)
            .to_vec()
        } else {
            std::env::vars_os()
                .map(|(k, v)| {
                    let mut kv = k;
                    kv.push("=");
                    kv.push(v);
                    kv
                })
                .collect()
        };
        for var in env_vars {
            let key = var
                .as_encoded_bytes()
                .split(|&b| b == b'=')
                .next()
                .map(<[u8]>::to_vec);
            env.retain(|e| {
                e.as_encoded_bytes()
                    .split(|&b| b == b'=')
                    .next()
                    .map(<[u8]>::to_vec)
                    != key
            });
            env.push(var);
        }
        match start_program(&program, fs, &mut host, &cwd, &guest_args, &env, seed) {
            Ok(process) => (process, program.to_string_lossy().into_owned()),
            Err(code) => return code,
        }
    };
    if recording {
        let Some(output) = output else {
            eprintln!("opencpu snapshot: -o FILE is required");
            return ExitCode::from(2);
        };
        if use_jit {
            enable_jit(&mut process);
        }
        return record(&mut process, &mut host, Path::new(&output));
    }
    let mut published = match Publisher::bind(&publish) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("opencpu: --publish: {e}");
            return ExitCode::from(2);
        }
    };
    if use_jit {
        enable_jit(&mut process);
        if let Some(n) = jit_threshold {
            process.set_jit_threshold(n);
        }
    }
    #[cfg(unix)]
    let raw_terminal = RawTerminal::enable();
    #[cfg(unix)]
    {
        host.raw = raw_terminal.is_some();
    }
    if from_snapshot.is_some() && host.interactive {
        // The snapshot's terminal was 80x24; this one may differ.
        process.window_resized();
    }
    let started = Instant::now();
    let result = run(&mut process, &mut host, &mut published);
    let elapsed = started.elapsed();
    #[cfg(unix)]
    drop(raw_terminal);
    if stats {
        let insts = process.instructions_executed();
        let secs = elapsed.as_secs_f64();
        eprintln!(
            "opencpu: {insts} guest instructions in {} blocks ({} translated, \
             {} compiled), {secs:.3} s, {:.1} M instructions/s",
            process.blocks_executed(),
            process.blocks_translated(),
            process.blocks_compiled(),
            insts as f64 / secs / 1e6
        );
        if host.image.is_some() {
            eprintln!(
                "opencpu: read {:.2} MB of the image in {} pieces",
                host.image_read.0 as f64 / 1e6,
                host.image_read.1
            );
        }
    }
    match result {
        Ok(exit) => {
            if let Exit::Signal { .. } = exit {
                eprintln!("opencpu: {name}: {exit}");
            }
            ExitCode::from(exit.status() as u8)
        }
        Err(e) => {
            eprintln!("opencpu: internal error: {e}");
            ExitCode::from(70)
        }
    }
}
