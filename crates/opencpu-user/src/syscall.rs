//! The Linux system calls a guest process can make (RISC-V numbering).
//!
//! This module dispatches calls and implements the ones about the process,
//! memory and time; [`files`](crate::files) implements files, directories
//! and file descriptors. Unknown calls return `-ENOSYS`, which C libraries
//! handle.

use opencpu_interp::Memory;

use crate::errno::*;
use crate::files;
use crate::host::Host;
use crate::memory::{PAGE_SIZE, page_ceil, page_floor};
use crate::process::{PID, Process, STACK_SIZE, Signal};

pub(crate) enum SyscallResult {
    /// Put this in `a0` and continue.
    Return(i64),
    /// The process exits with this status.
    Exit(i32),
    /// No input yet: suspend the process and run the call again later.
    Block,
    /// A signal (Ctrl-C) interrupted the call.
    Signal(Signal),
}

impl From<i64> for SyscallResult {
    fn from(value: i64) -> SyscallResult {
        SyscallResult::Return(value)
    }
}

// System call numbers (asm-generic, used by RISC-V).
pub(crate) mod nr {
    pub const GETCWD: u64 = 17;
    pub const DUP: u64 = 23;
    pub const DUP3: u64 = 24;
    pub const FCNTL: u64 = 25;
    pub const IOCTL: u64 = 29;
    pub const MKDIRAT: u64 = 34;
    pub const UNLINKAT: u64 = 35;
    pub const SYMLINKAT: u64 = 36;
    pub const LINKAT: u64 = 37;
    pub const RENAMEAT: u64 = 38;
    pub const STATFS: u64 = 43;
    pub const FSTATFS: u64 = 44;
    pub const TRUNCATE: u64 = 45;
    pub const FTRUNCATE: u64 = 46;
    pub const FACCESSAT: u64 = 48;
    pub const CHDIR: u64 = 49;
    pub const FCHDIR: u64 = 50;
    pub const FCHMOD: u64 = 52;
    pub const FCHMODAT: u64 = 53;
    pub const FCHOWNAT: u64 = 54;
    pub const FCHOWN: u64 = 55;
    pub const OPENAT: u64 = 56;
    pub const CLOSE: u64 = 57;
    pub const GETDENTS64: u64 = 61;
    pub const LSEEK: u64 = 62;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const READV: u64 = 65;
    pub const WRITEV: u64 = 66;
    pub const PREAD64: u64 = 67;
    pub const PWRITE64: u64 = 68;
    pub const READLINKAT: u64 = 78;
    pub const NEWFSTATAT: u64 = 79;
    pub const FSTAT: u64 = 80;
    pub const SYNC: u64 = 81;
    pub const FSYNC: u64 = 82;
    pub const FDATASYNC: u64 = 83;
    pub const UTIMENSAT: u64 = 88;
    pub const EXIT: u64 = 93;
    pub const EXIT_GROUP: u64 = 94;
    pub const SET_TID_ADDRESS: u64 = 96;
    pub const FUTEX: u64 = 98;
    pub const SET_ROBUST_LIST: u64 = 99;
    pub const CLOCK_GETTIME: u64 = 113;
    pub const SCHED_YIELD: u64 = 124;
    pub const RT_SIGACTION: u64 = 134;
    pub const RT_SIGPROCMASK: u64 = 135;
    pub const UNAME: u64 = 160;
    pub const UMASK: u64 = 166;
    pub const GETPID: u64 = 172;
    pub const GETPPID: u64 = 173;
    pub const GETUID: u64 = 174;
    pub const GETEUID: u64 = 175;
    pub const GETGID: u64 = 176;
    pub const GETEGID: u64 = 177;
    pub const GETTID: u64 = 178;
    pub const BRK: u64 = 214;
    pub const MUNMAP: u64 = 215;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const MADVISE: u64 = 233;
    pub const PRLIMIT64: u64 = 261;
    pub const RENAMEAT2: u64 = 276;
    pub const GETRANDOM: u64 = 278;
    pub const STATX: u64 = 291;
    pub const CLOSE_RANGE: u64 = 436;
    pub const FACCESSAT2: u64 = 439;
}

// mmap flags.
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;

/// Largest heap `brk` may grow to.
const BRK_LIMIT: u64 = 1 << 30;

pub(crate) fn dispatch(
    p: &mut Process,
    host: &mut dyn Host,
    number: u64,
    a: [u64; 6],
) -> SyscallResult {
    use SyscallResult::{Exit, Return};
    if let Some((sec, nsec)) = host.clock(0) {
        p.fs.now = crate::fs::Timespec { sec, nsec };
    }
    if let Some(result) = files::dispatch(p, host, number, a) {
        return result;
    }
    let r = match number {
        nr::EXIT | nr::EXIT_GROUP => return Exit(a[0] as i32),
        nr::SET_TID_ADDRESS | nr::GETPID | nr::GETTID => PID as i64,
        nr::GETPPID => 1,
        nr::GETUID | nr::GETEUID | nr::GETGID | nr::GETEGID => PID as i64,
        nr::SET_ROBUST_LIST | nr::SCHED_YIELD | nr::MPROTECT | nr::MADVISE => 0,
        nr::FUTEX => match a[1] & 0x7f {
            0 => EAGAIN, // FUTEX_WAIT: no other thread can change the value.
            1 => 0,      // FUTEX_WAKE: nobody is waiting.
            _ => ENOSYS,
        },
        nr::CLOCK_GETTIME => match host.clock(a[0] as i32) {
            Some((sec, nsec)) => {
                let ts = [sec.to_le_bytes(), nsec.to_le_bytes()].concat();
                write_or_fault(p, a[1], &ts, 0)
            }
            None => EINVAL,
        },
        nr::RT_SIGACTION => write_if_nonnull(p, a[2], &[0; 24]),
        nr::RT_SIGPROCMASK => write_if_nonnull(p, a[2], &[0; 8]),
        nr::UNAME => write_or_fault(p, a[0], &utsname(), 0),
        nr::BRK => brk(p, a[0]) as i64,
        nr::MMAP => mmap(p, a[0], a[1], a[3], a[4] as i32, a[5]),
        nr::MUNMAP => {
            if !a[0].is_multiple_of(PAGE_SIZE) || a[1] == 0 {
                EINVAL
            } else {
                p.mem.unmap(a[0], a[1]);
                p.flush_translations();
                0
            }
        }
        nr::PRLIMIT64 => {
            // Unlimited, except the stack (8 MiB) and open files (1024).
            let (cur, max) = match a[1] {
                3 => (STACK_SIZE, u64::MAX),
                7 => (1024, 1024),
                _ => (u64::MAX, u64::MAX),
            };
            let limit = [cur.to_le_bytes(), max.to_le_bytes()].concat();
            write_if_nonnull(p, a[3], &limit)
        }
        nr::GETRANDOM => {
            let mut buf = vec![0; (a[1] as usize).min(1 << 16)];
            host.random(&mut buf);
            write_or_fault(p, a[0], &buf, buf.len() as i64)
        }
        _ => ENOSYS,
    };
    Return(r)
}

pub(crate) fn read_guest(p: &mut Process, addr: u64, len: u64) -> Result<Vec<u8>, i64> {
    let mut buf = vec![0; usize::try_from(len).map_err(|_| EINVAL)?.min(1 << 24)];
    p.mem.read(addr, &mut buf).map_err(|_| EFAULT)?;
    Ok(buf)
}

/// Writes `data` at `addr`; returns `ok`, or `EFAULT`.
pub(crate) fn write_or_fault(p: &mut Process, addr: u64, data: &[u8], ok: i64) -> i64 {
    match p.mem.write(addr, data) {
        Ok(()) => ok,
        Err(_) => EFAULT,
    }
}

/// Writes `data` at `addr` unless it is null; returns 0, or `EFAULT`.
pub(crate) fn write_if_nonnull(p: &mut Process, addr: u64, data: &[u8]) -> i64 {
    if addr == 0 {
        0
    } else {
        write_or_fault(p, addr, data, 0)
    }
}

/// `brk(addr)`: grows or shrinks the heap and returns the new break, or the
/// current one if the request is invalid (Linux returns the old break on
/// failure).
fn brk(p: &mut Process, addr: u64) -> u64 {
    if addr < p.brk_start || addr > p.brk_start + BRK_LIMIT {
        return p.brk;
    }
    let (Some(old_end), Some(new_end)) = (page_ceil(p.brk), page_ceil(addr)) else {
        return p.brk;
    };
    if new_end > old_end {
        if !p.mem.is_free(old_end, new_end - old_end) {
            return p.brk;
        }
        p.mem.map(old_end, new_end - old_end);
    } else if new_end < old_end {
        p.mem.unmap(new_end, old_end - new_end);
        p.flush_translations();
    }
    p.brk = addr;
    addr
}

/// `mmap`: anonymous memory, or a private copy of a file's contents.
/// Changes to a shared file mapping are not written back to the file.
fn mmap(p: &mut Process, addr: u64, len: u64, flags: u64, fd: i32, offset: u64) -> i64 {
    let contents = if flags & MAP_ANONYMOUS == 0 {
        match files::file_contents(p, fd) {
            Ok(data) => Some(data),
            Err(e) => return e,
        }
    } else {
        None
    };
    let Some(map_len) = page_ceil(len).filter(|&l| l > 0) else {
        return EINVAL;
    };
    let start = if flags & MAP_FIXED != 0 {
        if !addr.is_multiple_of(PAGE_SIZE) {
            return EINVAL;
        }
        // Replaces whatever was there with zeroed pages.
        p.mem.unmap(addr, map_len);
        p.mem.map(addr, map_len);
        p.flush_translations();
        addr
    } else {
        // Top-down search for a free range below the last one handed out.
        let mut start = page_floor(p.mmap_next.saturating_sub(map_len));
        loop {
            if start < p.brk_start + BRK_LIMIT {
                return ENOMEM;
            }
            if p.mem.is_free(start, map_len) {
                p.mem.map(start, map_len);
                p.mmap_next = start;
                break start;
            }
            start -= PAGE_SIZE;
        }
    };
    if let Some(data) = contents {
        let from = (offset as usize).min(data.len());
        let to = (from + len as usize).min(data.len());
        p.mem.write(start, &data[from..to]).expect("just mapped");
    }
    start as i64
}

/// `struct utsname`: six 65-byte NUL-padded fields.
fn utsname() -> [u8; 390] {
    let mut u = [0u8; 390];
    let fields: [&[u8]; 6] = [
        b"Linux",
        b"opencpu",
        b"6.6.0",
        b"#1 OpenCPU",
        b"riscv64",
        b"(none)",
    ];
    for (i, f) in fields.iter().enumerate() {
        u[i * 65..i * 65 + f.len()].copy_from_slice(f);
    }
    u
}
