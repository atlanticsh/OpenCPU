//! `opencpu`: runs RISC-V Linux programs on this machine through OpenCPU.
//!
//! ```text
//! opencpu run [--strace] PROGRAM [ARGS...]
//! ```

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use opencpu_user::{Exit, Host, Process};

const USAGE: &str = "\
Usage: opencpu run [--strace] PROGRAM [ARGS...]

Runs a static RISC-V 64-bit Linux executable (RV64IMAC) through the OpenCPU
translator and interpreter.

Options:
  --strace    print every system call the program makes to stderr
  -h, --help  print this help
  -V, --version";

/// The real terminal, clock and randomness of this machine.
struct LocalHost {
    strace: bool,
    start: Instant,
    random: RandomState,
    random_counter: u64,
}

impl Host for LocalHost {
    fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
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
        match std::io::stdin().read(buf) {
            Ok(n) => n as i64,
            Err(_) => -5,
        }
    }

    fn is_tty(&mut self, fd: i32) -> bool {
        match fd {
            0 => std::io::stdin().is_terminal(),
            1 => std::io::stdout().is_terminal(),
            2 => std::io::stderr().is_terminal(),
            _ => false,
        }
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

    fn trace_syscall(&mut self, nr: u64, args: [u64; 6], result: i64) {
        if self.strace {
            let name = syscall_name(nr);
            let shown = &args[..arg_count(nr)];
            let args: Vec<String> = shown.iter().map(|a| format!("{a:#x}")).collect();
            eprintln!("[strace] {name}({}) = {result}", args.join(", "));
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
        222 => "mmap",
        226 => "mprotect",
        261 => "prlimit64",
        278 => "getrandom",
        _ => return format!("syscall_{nr}"),
    };
    name.to_owned()
}

fn arg_count(nr: u64) -> usize {
    match nr {
        93 | 94 | 96 | 160 | 214 => 1,
        57 => 1,
        17 | 113 | 215 | 99 => 2,
        29 | 63 | 64 | 65 | 66 | 62 | 278 | 226 => 3,
        134 | 135 | 261 => 4,
        222 => 6,
        _ => 6,
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mut strace = false;
    match args.next().as_deref().and_then(|a| a.to_str()) {
        Some("run") => {}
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
    }

    let mut program = None;
    let mut guest_args = Vec::new();
    for arg in args {
        if program.is_none() && arg == "--strace" {
            strace = true;
        } else if program.is_none() {
            program = Some(arg);
        } else {
            guest_args.push(arg);
        }
    }
    let Some(program) = program else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    let elf = match std::fs::read(&program) {
        Ok(elf) => elf,
        Err(e) => {
            eprintln!("opencpu: {}: {e}", program.to_string_lossy());
            return ExitCode::from(127);
        }
    };

    let argv_owned: Vec<Vec<u8>> = std::iter::once(&program)
        .chain(&guest_args)
        .map(|a| a.as_encoded_bytes().to_vec())
        .collect();
    let envp_owned: Vec<Vec<u8>> = std::env::vars_os()
        .map(|(k, v)| {
            let mut kv = k.as_encoded_bytes().to_vec();
            kv.push(b'=');
            kv.extend_from_slice(v.as_encoded_bytes());
            kv
        })
        .collect();
    let argv: Vec<&[u8]> = argv_owned.iter().map(Vec::as_slice).collect();
    let envp: Vec<&[u8]> = envp_owned.iter().map(Vec::as_slice).collect();

    let mut host = LocalHost {
        strace,
        start: Instant::now(),
        random: RandomState::new(),
        random_counter: 0,
    };
    let mut seed = [0u8; 16];
    host.random(&mut seed);

    let mut process = match Process::load(&elf, &argv, &envp, seed) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("opencpu: {}: {e}", program.to_string_lossy());
            return ExitCode::from(126);
        }
    };
    match process.run(&mut host) {
        Ok(exit) => {
            if let Exit::Signal { .. } = exit {
                eprintln!("opencpu: {}: {exit}", program.to_string_lossy());
            }
            ExitCode::from(exit.status() as u8)
        }
        Err(e) => {
            eprintln!("opencpu: internal error: {e}");
            ExitCode::from(70)
        }
    }
}
