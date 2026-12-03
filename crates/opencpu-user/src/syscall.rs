//! The Linux system calls a guest process can make (RISC-V numbering).
//!
//! Only what static C programs need to start, print and exit is here so far.
//! There is no file system yet: file descriptors 0, 1 and 2 go to the
//! [`Host`]. Unknown calls return `-ENOSYS`, which C libraries handle.

use opencpu_interp::Memory;

use crate::host::Host;
use crate::memory::{PAGE_SIZE, page_ceil, page_floor};
use crate::process::{PID, Process, STACK_SIZE};

pub(crate) enum SyscallResult {
    /// Put this in `a0` and continue.
    Return(i64),
    /// The process exits with this status.
    Exit(i32),
}

// errno values.
const ENOENT: i64 = 2;
const EBADF: i64 = 9;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ESPIPE: i64 = 29;
const ENOSYS: i64 = 38;

// System call numbers (asm-generic, used by RISC-V).
const GETCWD: u64 = 17;
const IOCTL: u64 = 29;
const FACCESSAT: u64 = 48;
const OPENAT: u64 = 56;
const CLOSE: u64 = 57;
const LSEEK: u64 = 62;
const READ: u64 = 63;
const WRITE: u64 = 64;
const READV: u64 = 65;
const WRITEV: u64 = 66;
const NEWFSTATAT: u64 = 79;
const FSTAT: u64 = 80;
const EXIT: u64 = 93;
const EXIT_GROUP: u64 = 94;
const SET_TID_ADDRESS: u64 = 96;
const FUTEX: u64 = 98;
const SET_ROBUST_LIST: u64 = 99;
const CLOCK_GETTIME: u64 = 113;
const SCHED_YIELD: u64 = 124;
const RT_SIGACTION: u64 = 134;
const RT_SIGPROCMASK: u64 = 135;
const UNAME: u64 = 160;
const GETPID: u64 = 172;
const GETPPID: u64 = 173;
const GETUID: u64 = 174;
const GETEUID: u64 = 175;
const GETGID: u64 = 176;
const GETEGID: u64 = 177;
const GETTID: u64 = 178;
const BRK: u64 = 214;
const MUNMAP: u64 = 215;
const MMAP: u64 = 222;
const MPROTECT: u64 = 226;
const MADVISE: u64 = 233;
const PRLIMIT64: u64 = 261;
const GETRANDOM: u64 = 278;

// ioctl requests.
const TCGETS: u64 = 0x5401;
const TIOCGWINSZ: u64 = 0x5413;

// mmap flags.
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;

/// Largest heap `brk` may grow to.
const BRK_LIMIT: u64 = 1 << 30;

pub(crate) fn dispatch(
    p: &mut Process,
    host: &mut dyn Host,
    nr: u64,
    a: [u64; 6],
) -> SyscallResult {
    use SyscallResult::{Exit, Return};
    let fd = a[0] as i32;
    let r = match nr {
        READ => {
            let mut buf = vec![0; (a[2] as usize).min(1 << 20)];
            let n = host.read(fd, &mut buf);
            if n > 0 && p.mem.write(a[1], &buf[..n as usize]).is_err() {
                return Return(-EFAULT);
            }
            n
        }
        WRITE => match read_guest(p, a[1], a[2]) {
            Ok(data) => host.write(fd, &data),
            Err(e) => e,
        },
        READV | WRITEV => vectored(p, host, nr == WRITEV, fd, a[1], a[2]),
        IOCTL => match a[1] {
            TCGETS if host.is_tty(fd) => write_or_fault(p, a[2], &[0; 36], 0),
            TIOCGWINSZ if host.is_tty(fd) => {
                let winsize = [24u16, 80, 0, 0].map(u16::to_le_bytes).concat();
                write_or_fault(p, a[2], &winsize, 0)
            }
            _ => -ENOTTY,
        },
        OPENAT | FACCESSAT | NEWFSTATAT => -ENOENT,
        CLOSE => std_fd(fd, 0),
        LSEEK => std_fd(fd, -ESPIPE),
        FSTAT => match std_fd(fd, 0) {
            0 => write_or_fault(p, a[1], &char_device_stat(), 0),
            e => e,
        },
        GETCWD => write_or_fault(p, a[0], b"/\0", 2),
        EXIT | EXIT_GROUP => return Exit(a[0] as i32),
        SET_TID_ADDRESS | GETPID | GETTID => PID as i64,
        GETPPID => 1,
        GETUID | GETEUID | GETGID | GETEGID => PID as i64,
        SET_ROBUST_LIST | SCHED_YIELD | MPROTECT | MADVISE => 0,
        FUTEX => match a[1] & 0x7f {
            0 => -EAGAIN, // FUTEX_WAIT: no other thread can change the value.
            1 => 0,       // FUTEX_WAKE: nobody is waiting.
            _ => -ENOSYS,
        },
        CLOCK_GETTIME => match host.clock(a[0] as i32) {
            Some((sec, nsec)) => {
                let ts = [sec.to_le_bytes(), nsec.to_le_bytes()].concat();
                write_or_fault(p, a[1], &ts, 0)
            }
            None => -EINVAL,
        },
        RT_SIGACTION => write_if_nonnull(p, a[2], &[0; 24]),
        RT_SIGPROCMASK => write_if_nonnull(p, a[2], &[0; 8]),
        UNAME => write_or_fault(p, a[0], &utsname(), 0),
        BRK => brk(p, a[0]) as i64,
        MMAP => mmap(p, a[0], a[1], a[3], a[4] as i32),
        MUNMAP => {
            if !a[0].is_multiple_of(PAGE_SIZE) || a[1] == 0 {
                -EINVAL
            } else {
                p.mem.unmap(a[0], a[1]);
                p.flush_translations();
                0
            }
        }
        PRLIMIT64 => {
            // Unlimited, except the stack (8 MiB) and open files (1024).
            let (cur, max) = match a[1] {
                3 => (STACK_SIZE, u64::MAX),
                7 => (1024, 1024),
                _ => (u64::MAX, u64::MAX),
            };
            let limit = [cur.to_le_bytes(), max.to_le_bytes()].concat();
            write_if_nonnull(p, a[3], &limit)
        }
        GETRANDOM => {
            let mut buf = vec![0; (a[1] as usize).min(1 << 16)];
            host.random(&mut buf);
            write_or_fault(p, a[0], &buf, buf.len() as i64)
        }
        _ => -ENOSYS,
    };
    Return(r)
}

/// `ok` for the standard descriptors 0, 1 and 2; `-EBADF` for any other.
fn std_fd(fd: i32, ok: i64) -> i64 {
    if (0..=2).contains(&fd) { ok } else { -EBADF }
}

fn read_guest(p: &mut Process, addr: u64, len: u64) -> Result<Vec<u8>, i64> {
    let mut buf = vec![0; usize::try_from(len).map_err(|_| -EINVAL)?.min(1 << 24)];
    p.mem.read(addr, &mut buf).map_err(|_| -EFAULT)?;
    Ok(buf)
}

/// Writes `data` at `addr`; returns `ok`, or `-EFAULT`.
fn write_or_fault(p: &mut Process, addr: u64, data: &[u8], ok: i64) -> i64 {
    match p.mem.write(addr, data) {
        Ok(()) => ok,
        Err(_) => -EFAULT,
    }
}

/// Writes `data` at `addr` unless it is null; returns 0, or `-EFAULT`.
fn write_if_nonnull(p: &mut Process, addr: u64, data: &[u8]) -> i64 {
    if addr == 0 {
        0
    } else {
        write_or_fault(p, addr, data, 0)
    }
}

/// `readv`/`writev`: an array of `iovcnt` `{ base, len }` pairs at `iov`.
fn vectored(
    p: &mut Process,
    host: &mut dyn Host,
    write: bool,
    fd: i32,
    iov: u64,
    iovcnt: u64,
) -> i64 {
    let mut total = 0i64;
    for i in 0..iovcnt.min(1024) {
        let Ok(pair) = read_guest(p, iov + i * 16, 16) else {
            return -EFAULT;
        };
        let base = u64::from_le_bytes(pair[..8].try_into().unwrap());
        let len = u64::from_le_bytes(pair[8..].try_into().unwrap());
        let n = if write {
            match read_guest(p, base, len) {
                Ok(data) => host.write(fd, &data),
                Err(e) => e,
            }
        } else {
            let mut buf = vec![0; len as usize];
            let n = host.read(fd, &mut buf);
            if n > 0 && p.mem.write(base, &buf[..n as usize]).is_err() {
                return -EFAULT;
            }
            n
        };
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total += n;
        if (n as u64) < len {
            break;
        }
    }
    total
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

/// Anonymous `mmap`. File mappings need a file system, which comes later.
fn mmap(p: &mut Process, addr: u64, len: u64, flags: u64, fd: i32) -> i64 {
    if flags & MAP_ANONYMOUS == 0 {
        return if fd < 0 { -EBADF } else { -ENODEV };
    }
    let Some(len) = page_ceil(len).filter(|&l| l > 0) else {
        return -EINVAL;
    };
    if flags & MAP_FIXED != 0 {
        if !addr.is_multiple_of(PAGE_SIZE) {
            return -EINVAL;
        }
        // Replaces whatever was there with zeroed pages.
        p.mem.unmap(addr, len);
        p.mem.map(addr, len);
        p.flush_translations();
        return addr as i64;
    }
    // Top-down search for a free range below the last one handed out.
    let mut start = page_floor(p.mmap_next.saturating_sub(len));
    while start >= p.brk_start + BRK_LIMIT {
        if p.mem.is_free(start, len) {
            p.mem.map(start, len);
            p.mmap_next = start;
            return start as i64;
        }
        start -= PAGE_SIZE;
    }
    -ENOMEM
}

/// `struct stat` of a character device (a terminal), as `fstat` on 0, 1, 2.
fn char_device_stat() -> [u8; 128] {
    let mut st = [0u8; 128];
    st[16..20].copy_from_slice(&0o020620u32.to_le_bytes()); // st_mode: S_IFCHR | 0620
    st[20..24].copy_from_slice(&1u32.to_le_bytes()); // st_nlink
    st[56..60].copy_from_slice(&1024u32.to_le_bytes()); // st_blksize
    st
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
