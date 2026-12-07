//! The Linux system calls a guest process can make (RISC-V numbering).
//!
//! This module dispatches calls and implements the ones about the process,
//! memory and time; [`files`](crate::files) implements files, directories
//! and file descriptors. Unknown calls return `-ENOSYS`, which C libraries
//! handle.

use opencpu_interp::Memory;

use crate::errno::*;
use crate::events;
use crate::files;
use crate::futex;
use crate::host::Host;
use crate::mm;
use crate::process::Process;
use crate::signal::{self, Sigaction, UNBLOCKABLE};
use crate::socket;
use crate::task;
use crate::timers;

pub(crate) enum SyscallResult {
    /// Put this in `a0` and continue.
    Return(i64),
    /// The call set the registers itself (`execve`, `rt_sigreturn`).
    Done,
    /// The process exits with this status (`exit_group`).
    Exit(i32),
    /// The calling thread exits (`exit`); the last one ends the process.
    ExitThread(i32),
    /// The call cannot complete yet: suspend the process and run the call
    /// again later.
    Block(BlockReason),
}

impl From<Result<i64, SyscallResult>> for SyscallResult {
    fn from(r: Result<i64, SyscallResult>) -> SyscallResult {
        match r {
            Ok(v) => SyscallResult::Return(v),
            Err(stop) => stop,
        }
    }
}

/// Calls a signal handler always interrupts with `EINTR`, even with
/// `SA_RESTART` (`signal(7)`): waiting on many descriptors, sleeping, and
/// waiting for signals.
pub(crate) fn never_restarted(number: u64) -> bool {
    matches!(
        number,
        nr::PPOLL
            | nr::PSELECT6
            | nr::EPOLL_PWAIT
            | nr::EPOLL_PWAIT2
            | nr::NANOSLEEP
            | nr::CLOCK_NANOSLEEP
            | nr::RT_SIGTIMEDWAIT
            | nr::RT_SIGSUSPEND
    )
}

/// Why a call waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockReason {
    /// For the host: keyboard input. Retried on the next `step`.
    HostInput,
    /// For another guest process (a pipe, a child, a timer). Retried
    /// whenever the process is scheduled.
    Retry,
}

/// A result some calls return to say "wait, and run again" (a terminal
/// access that stopped the caller).
pub(crate) const RESTART: i64 = i64::MIN + 2;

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
    pub const FALLOCATE: u64 = 47;
    pub const FLOCK: u64 = 32;
    pub const FACCESSAT: u64 = 48;
    pub const CHDIR: u64 = 49;
    pub const FCHDIR: u64 = 50;
    pub const FCHMOD: u64 = 52;
    pub const FCHMODAT: u64 = 53;
    pub const FCHOWNAT: u64 = 54;
    pub const FCHOWN: u64 = 55;
    pub const OPENAT: u64 = 56;
    pub const PIPE2: u64 = 59;
    pub const CLOSE: u64 = 57;
    pub const GETDENTS64: u64 = 61;
    pub const LSEEK: u64 = 62;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const READV: u64 = 65;
    pub const WRITEV: u64 = 66;
    pub const PREAD64: u64 = 67;
    pub const PWRITE64: u64 = 68;
    pub const PPOLL: u64 = 73;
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
    pub const NANOSLEEP: u64 = 101;
    pub const CLOCK_NANOSLEEP: u64 = 115;
    pub const CLOCK_GETTIME: u64 = 113;
    pub const SCHED_GETAFFINITY: u64 = 123;
    pub const SCHED_YIELD: u64 = 124;
    pub const KILL: u64 = 129;
    pub const TKILL: u64 = 130;
    pub const TGKILL: u64 = 131;
    pub const SIGALTSTACK: u64 = 132;
    pub const RT_SIGSUSPEND: u64 = 133;
    pub const RT_SIGACTION: u64 = 134;
    pub const RT_SIGPROCMASK: u64 = 135;
    pub const RT_SIGPENDING: u64 = 136;
    pub const RT_SIGQUEUEINFO: u64 = 138;
    pub const RT_SIGRETURN: u64 = 139;
    pub const RT_TGSIGQUEUEINFO: u64 = 240;
    pub const RISCV_FLUSH_ICACHE: u64 = 259;
    pub const TIMES: u64 = 153;
    pub const SETPGID: u64 = 154;
    pub const GETPGID: u64 = 155;
    pub const GETSID: u64 = 156;
    pub const SETSID: u64 = 157;
    pub const UNAME: u64 = 160;
    pub const SYSINFO: u64 = 179;
    pub const GETRUSAGE: u64 = 165;
    pub const UMASK: u64 = 166;
    pub const GETPID: u64 = 172;
    pub const GETPPID: u64 = 173;
    pub const GETUID: u64 = 174;
    pub const GETEUID: u64 = 175;
    pub const GETGID: u64 = 176;
    pub const GETEGID: u64 = 177;
    pub const GETGROUPS: u64 = 158;
    pub const GETTID: u64 = 178;
    pub const BRK: u64 = 214;
    pub const MUNMAP: u64 = 215;
    pub const MREMAP: u64 = 216;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const MSYNC: u64 = 227;
    pub const MLOCK: u64 = 228;
    pub const MUNLOCK: u64 = 229;
    pub const MLOCKALL: u64 = 230;
    pub const MUNLOCKALL: u64 = 231;
    pub const MADVISE: u64 = 233;
    pub const WAIT4: u64 = 260;
    pub const PRLIMIT64: u64 = 261;
    pub const RENAMEAT2: u64 = 276;
    pub const GETRANDOM: u64 = 278;
    pub const STATX: u64 = 291;
    pub const CLOSE_RANGE: u64 = 436;
    pub const FACCESSAT2: u64 = 439;
    pub const EVENTFD2: u64 = 19;
    pub const EPOLL_CREATE1: u64 = 20;
    pub const EPOLL_CTL: u64 = 21;
    pub const EPOLL_PWAIT: u64 = 22;
    pub const PSELECT6: u64 = 72;
    pub const SIGNALFD4: u64 = 74;
    pub const TIMERFD_CREATE: u64 = 85;
    pub const TIMERFD_SETTIME: u64 = 86;
    pub const TIMERFD_GETTIME: u64 = 87;
    pub const GETITIMER: u64 = 102;
    pub const SETITIMER: u64 = 103;
    pub const TIMER_CREATE: u64 = 107;
    pub const TIMER_GETTIME: u64 = 108;
    pub const TIMER_GETOVERRUN: u64 = 109;
    pub const TIMER_SETTIME: u64 = 110;
    pub const TIMER_DELETE: u64 = 111;
    pub const CLOCK_GETRES: u64 = 114;
    pub const RT_SIGTIMEDWAIT: u64 = 137;
    pub const SOCKET: u64 = 198;
    pub const SOCKETPAIR: u64 = 199;
    pub const BIND: u64 = 200;
    pub const LISTEN: u64 = 201;
    pub const ACCEPT: u64 = 202;
    pub const CONNECT: u64 = 203;
    pub const GETSOCKNAME: u64 = 204;
    pub const GETPEERNAME: u64 = 205;
    pub const SENDTO: u64 = 206;
    pub const RECVFROM: u64 = 207;
    pub const SETSOCKOPT: u64 = 208;
    pub const GETSOCKOPT: u64 = 209;
    pub const SHUTDOWN: u64 = 210;
    pub const SENDMSG: u64 = 211;
    pub const RECVMSG: u64 = 212;
    pub const ACCEPT4: u64 = 242;
    pub const EPOLL_PWAIT2: u64 = 441;
    pub const INOTIFY_INIT1: u64 = 26;
    pub const INOTIFY_ADD_WATCH: u64 = 27;
    pub const INOTIFY_RM_WATCH: u64 = 28;
    pub const PREADV: u64 = 69;
    pub const PWRITEV: u64 = 70;
    pub const SENDFILE: u64 = 71;
    pub const SPLICE: u64 = 76;
    pub const TEE: u64 = 77;
    pub const WAITID: u64 = 95;
    pub const SCHED_SETPARAM: u64 = 118;
    pub const SCHED_SETSCHEDULER: u64 = 119;
    pub const SCHED_GETSCHEDULER: u64 = 120;
    pub const SCHED_GETPARAM: u64 = 121;
    pub const SCHED_SETAFFINITY: u64 = 122;
    pub const SCHED_GET_PRIORITY_MAX: u64 = 125;
    pub const SCHED_GET_PRIORITY_MIN: u64 = 126;
    pub const SCHED_RR_GET_INTERVAL: u64 = 127;
    pub const SETPRIORITY: u64 = 140;
    pub const GETPRIORITY: u64 = 141;
    pub const SETREGID: u64 = 143;
    pub const SETGID: u64 = 144;
    pub const SETREUID: u64 = 145;
    pub const SETUID: u64 = 146;
    pub const SETRESUID: u64 = 147;
    pub const GETRESUID: u64 = 148;
    pub const SETRESGID: u64 = 149;
    pub const GETRESGID: u64 = 150;
    pub const SETFSUID: u64 = 151;
    pub const SETFSGID: u64 = 152;
    pub const SETGROUPS: u64 = 159;
    pub const PRCTL: u64 = 167;
    pub const GETCPU: u64 = 168;
    pub const COPY_FILE_RANGE: u64 = 285;
    pub const PREADV2: u64 = 286;
    pub const PWRITEV2: u64 = 287;
}

/// Runs system call `number`: as the calling process's user, as far as
/// the file system is concerned, with `/proc` up to date and closed
/// pseudo-terminals tidied away.
pub(crate) fn dispatch(
    p: &mut Process,
    host: &mut dyn Host,
    number: u64,
    a: [u64; 6],
) -> SyscallResult {
    if let Some((sec, nsec)) = host.clock(0) {
        p.fs.now = crate::fs::Timespec { sec, nsec };
    }
    crate::procfs::sync(p);
    p.fs.who = p.task.cred.who();
    let machine = p.is_machine();
    if machine {
        p.fs.reader = Some(p.pid);
        p.fs.pending = None;
    }
    let result = dispatch_as_user(p, host, number, a);
    p.fs.who = crate::fs::Who::root();
    if machine {
        p.fs.reader = None;
        let waits = matches!(result, SyscallResult::Block(_));
        p.note_wait(number, a, waits);
    }
    if !p.ptys.is_empty() {
        crate::pty::sweep(p);
    }
    result
}

fn dispatch_as_user(
    p: &mut Process,
    host: &mut dyn Host,
    number: u64,
    a: [u64; 6],
) -> SyscallResult {
    use SyscallResult::{Exit, Return};
    if let Some(result) = files::dispatch(p, host, number, a) {
        return result;
    }
    let r = match number {
        nr::EXIT => return SyscallResult::ExitThread(a[0] as i32),
        nr::EXIT_GROUP => return Exit(a[0] as i32),
        nr::GETPID => i64::from(p.pid),
        nr::GETTID => i64::from(p.tid),
        nr::SET_TID_ADDRESS => {
            p.clear_tid = a[0];
            i64::from(p.tid)
        }
        nr::GETPPID => i64::from(p.ppid),
        nr::GETUID => i64::from(p.task.cred.ruid),
        nr::GETEUID => i64::from(p.task.cred.euid),
        nr::GETGID => i64::from(p.task.cred.rgid),
        nr::GETEGID => i64::from(p.task.cred.egid),
        nr::GETGROUPS => task::getgroups(p, a[0], a[1]),
        nr::SETGROUPS => task::setgroups(p, a[0], a[1]),
        nr::SETUID | nr::SETGID => task::setid(p, a[0], number == nr::SETGID),
        nr::SETREUID | nr::SETREGID => task::setreid(p, a[0], a[1], number == nr::SETREGID),
        nr::SETRESUID | nr::SETRESGID => {
            task::setresid(p, [a[0], a[1], a[2]], number == nr::SETRESGID)
        }
        nr::GETRESUID | nr::GETRESGID => {
            task::getresid(p, [a[0], a[1], a[2]], number == nr::GETRESGID)
        }
        nr::SETFSUID | nr::SETFSGID => task::setfsid(p, a[0], number == nr::SETFSGID),
        nr::GETPRIORITY => task::getpriority(p, a[0], a[1]),
        nr::SETPRIORITY => task::setpriority(p, a[0], a[1], a[2] as i32 as i64),
        nr::PRCTL => task::prctl(p, a[0], a[1], a),
        // One CPU, one node.
        nr::GETCPU => {
            let _ = write_if_nonnull(p, a[0], &0u32.to_le_bytes());
            write_if_nonnull(p, a[1], &0u32.to_le_bytes())
        }
        nr::SCHED_SETAFFINITY => task::sched_setaffinity(p, a[0], a[1], a[2]),
        nr::SCHED_SETSCHEDULER => task::sched_setscheduler(p, a[0], a[1], a[2]),
        nr::SCHED_SETPARAM => {
            let policy = u64::from(p.task.policy);
            task::sched_setscheduler(p, a[0], policy, a[1])
        }
        nr::SCHED_GETSCHEDULER => match p.task_of(if a[0] == 0 { p.pid } else { a[0] as u32 }) {
            Some(t) => i64::from(t.policy),
            None => ESRCH,
        },
        nr::SCHED_GETPARAM => {
            if a[0] != 0 && p.task_of(a[0] as u32).is_none() {
                ESRCH
            } else {
                write_or_fault(p, a[1], &0u32.to_le_bytes(), 0)
            }
        }
        nr::SCHED_GET_PRIORITY_MAX | nr::SCHED_GET_PRIORITY_MIN => match a[0] {
            1 | 2 if number == nr::SCHED_GET_PRIORITY_MAX => 99,
            1 | 2 => 1,
            0 | 3 | 5 => 0,
            _ => EINVAL,
        },
        // A round-robin slice of 100 ms.
        nr::SCHED_RR_GET_INTERVAL => write_or_fault(p, a[1], &events::timespec(100_000_000), 0),
        nr::WAITID => return p.sys_waitid(a[0], a[1], a[2], a[3], a[4]),
        nr::INOTIFY_INIT1 => crate::inotify::init1(p, a[0]),
        nr::INOTIFY_ADD_WATCH => crate::inotify::add_watch(p, a[0] as i32, a[1], a[2]),
        nr::INOTIFY_RM_WATCH => crate::inotify::rm_watch(p, a[0] as i32, a[1] as i32),
        nr::CLONE => p.sys_clone(a[0], a[1], a[2], a[3], a[4]),
        nr::EXECVE => return p.sys_execve(host, a[0], a[1], a[2]),
        nr::WAIT4 => return p.sys_wait4(a[0] as i32 as i64, a[1], a[2], a[3]),
        nr::KILL => p.sys_kill(a[0] as i32 as i64, a[1]),
        nr::TKILL => p.sys_tkill(None, a[0] as i32 as i64, a[1]),
        nr::TGKILL => p.sys_tkill(Some(a[0] as i32 as i64), a[1] as i32 as i64, a[2]),
        nr::RT_SIGACTION => rt_sigaction(p, a[0], a[1], a[2]),
        nr::RT_SIGPROCMASK => rt_sigprocmask(p, a[0], a[1], a[2]),
        nr::RT_SIGRETURN => return p.sys_sigreturn(),
        nr::RT_SIGSUSPEND => match read_guest(p, a[0], 8) {
            Ok(m) => return p.sys_sigsuspend(u64::from_le_bytes(m.try_into().unwrap())),
            Err(e) => e,
        },
        nr::SIGALTSTACK => p.sys_sigaltstack(a[0], a[1]),
        // `__riscv_flush_icache(start, end, flags)`: what `fence.i` does on
        // the calling thread, for every thread (there is one cache here).
        nr::RISCV_FLUSH_ICACHE => {
            if a[2] & !1 != 0 {
                EINVAL
            } else {
                p.sync_instruction_cache();
                0
            }
        }
        nr::RT_SIGPENDING => {
            // The pending signals that are blocked (the others would have
            // been delivered).
            if a[1] > 8 {
                EINVAL
            } else {
                let set = (p.sig.pending & p.sig.mask).to_le_bytes();
                write_or_fault(p, a[0], &set[..a[1] as usize], 0)
            }
        }
        nr::RT_SIGQUEUEINFO => p.sys_sigqueueinfo(a[0] as i32 as i64, None, a[1], a[2]),
        nr::RT_TGSIGQUEUEINFO => {
            p.sys_sigqueueinfo(a[0] as i32 as i64, Some(a[1] as i32 as i64), a[2], a[3])
        }
        nr::SETPGID => p.sys_setpgid(a[0], a[1]),
        nr::GETPGID => p.sys_get_group(a[0], false),
        nr::GETSID => p.sys_get_group(a[0], true),
        nr::SETSID => p.sys_setsid(),
        nr::GETRUSAGE => task::getrusage(p, host, a[0] as i64, a[1]),
        nr::TIMES => task::times(p, host, a[0]),
        nr::NANOSLEEP | nr::CLOCK_NANOSLEEP => {
            let (req, absolute) = if number == nr::NANOSLEEP {
                (a[0], false)
            } else {
                (a[2], a[1] & 1 != 0)
            };
            match read_guest(p, req, 16) {
                Ok(ts) => {
                    let sec = i64::from_le_bytes(ts[0..8].try_into().unwrap());
                    let nsec = i64::from_le_bytes(ts[8..16].try_into().unwrap());
                    let ns = i128::from(sec) * 1_000_000_000 + i128::from(nsec);
                    return match p.sys_sleep(host, ns, absolute) {
                        // CLOCK_NANOSLEEP returns 0 or a positive errno.
                        SyscallResult::Return(_) => Return(0),
                        other => other,
                    };
                }
                Err(e) if number == nr::CLOCK_NANOSLEEP => -e,
                Err(e) => e,
            }
        }
        nr::SET_ROBUST_LIST => 0,
        nr::SCHED_YIELD => {
            p.yield_now = true;
            0
        }
        nr::FUTEX => return futex::futex(p, host, a),
        nr::EVENTFD2 => events::eventfd2(p, a[0], a[1]),
        nr::EPOLL_CREATE1 => events::epoll_create1(p, a[0]),
        nr::EPOLL_CTL => events::epoll_ctl(p, a[0] as i32, a[1], a[2] as i32, a[3]),
        nr::EPOLL_PWAIT | nr::EPOLL_PWAIT2 => {
            return events::epoll_pwait(p, host, a, number == nr::EPOLL_PWAIT2).into();
        }
        nr::PSELECT6 => return events::pselect6(p, host, a).into(),
        nr::SIGNALFD4 => events::signalfd4(p, a[0] as i32, a[1], a[2], a[3]),
        nr::TIMERFD_CREATE => events::timerfd_create(p, a[0], a[1]),
        nr::TIMERFD_SETTIME => events::timerfd_settime(p, host, a[0] as i32, a[1], a[2], a[3]),
        nr::TIMERFD_GETTIME => events::timerfd_gettime(p, host, a[0] as i32, a[1]),
        nr::RT_SIGTIMEDWAIT => return events::rt_sigtimedwait(p, host, a).into(),
        nr::GETITIMER => timers::getitimer(p, host, a[0], a[1]),
        nr::SETITIMER => timers::setitimer(p, host, a[0], a[1], a[2]),
        nr::TIMER_CREATE => timers::timer_create(p, a[0], a[1], a[2]),
        nr::TIMER_SETTIME => timers::timer_settime(p, host, a[0], a[1], a[2], a[3]),
        nr::TIMER_GETTIME => timers::timer_gettime(p, host, a[0], a[1]),
        nr::TIMER_GETOVERRUN => timers::timer_getoverrun(p, a[0]),
        nr::TIMER_DELETE => timers::timer_delete(p, a[0]),
        nr::CLOCK_GETRES => match task::cpu_clock(p, host, a[0] as i32) {
            Some(Err(e)) => e,
            Some(Ok(_)) => write_if_nonnull(p, a[1], &events::timespec(1)),
            // Nanosecond resolution on every clock the host gives.
            None if a[0] <= 11 => write_if_nonnull(p, a[1], &events::timespec(1)),
            None => EINVAL,
        },
        nr::SOCKET => socket::socket(p, a[0], a[1], a[2]),
        nr::SOCKETPAIR => socket::socketpair(p, a[0], a[1], a[3]),
        nr::BIND => socket::bind(p, a[0] as i32, a[1], a[2]),
        nr::LISTEN => socket::listen(p, a[0] as i32),
        nr::CONNECT => return socket::connect(p, host, a[0] as i32, a[1], a[2]).into(),
        nr::ACCEPT => return socket::accept(p, a[0] as i32, a[1], a[2], 0).into(),
        nr::ACCEPT4 => return socket::accept(p, a[0] as i32, a[1], a[2], a[3]).into(),
        nr::SENDTO => return socket::sendto(p, host, a).into(),
        nr::RECVFROM => return socket::recvfrom(p, host, a).into(),
        nr::SENDMSG => return socket::sendmsg(p, host, a[0] as i32, a[1], a[2]).into(),
        nr::RECVMSG => return socket::recvmsg(p, host, a[0] as i32, a[1], a[2]).into(),
        nr::SHUTDOWN => socket::shutdown(p, host, a[0] as i32, a[1]),
        nr::GETSOCKOPT => socket::getsockopt(p, host, a[0] as i32, a[1], a[2], a[3], a[4]),
        nr::SETSOCKOPT => socket::setsockopt(p, a[0] as i32, a[1], a[2], a[3], a[4]),
        nr::GETSOCKNAME | nr::GETPEERNAME => {
            socket::sockname(p, a[0] as i32, a[1], a[2], number == nr::GETPEERNAME)
        }
        nr::CLOCK_GETTIME => match task::cpu_clock(p, host, a[0] as i32) {
            Some(Ok(ns)) => write_or_fault(p, a[1], &events::timespec(ns), 0),
            Some(Err(e)) => e,
            None => match host.clock(a[0] as i32) {
                Some((sec, nsec)) => {
                    let ts = [sec.to_le_bytes(), nsec.to_le_bytes()].concat();
                    write_or_fault(p, a[1], &ts, 0)
                }
                None => EINVAL,
            },
        },
        nr::UNAME => write_or_fault(p, a[0], &utsname(), 0),
        nr::SCHED_GETAFFINITY => {
            // One CPU: bit 0 of an 8-byte mask.
            if a[1] < 8 {
                EINVAL
            } else {
                write_or_fault(p, a[2], &1u64.to_le_bytes(), 8)
            }
        }
        nr::SYSINFO => {
            // struct sysinfo: uptime, loads[3], totalram, freeram, sharedram,
            // bufferram, totalswap, freeswap, procs (u16), totalhigh,
            // freehigh, mem_unit (u32). Matches /proc/meminfo.
            let mut info = [0u8; 112];
            let uptime = host.clock(1).map_or(0, |(sec, _)| sec);
            info[0..8].copy_from_slice(&uptime.to_le_bytes());
            info[32..40].copy_from_slice(&(2u64 << 30).to_le_bytes());
            info[40..48].copy_from_slice(&(1u64 << 30).to_le_bytes());
            info[80..82].copy_from_slice(&(p.process_count() as u16).to_le_bytes());
            info[104..108].copy_from_slice(&1u32.to_le_bytes());
            write_or_fault(p, a[0], &info, 0)
        }
        nr::BRK => mm::brk(p, a[0]) as i64,
        nr::MMAP => mm::mmap(p, a[0], a[1], a[2], a[3], a[4] as i32, a[5]),
        nr::MUNMAP => mm::munmap(p, a[0], a[1]),
        nr::MPROTECT => mm::mprotect(p, a[0], a[1], a[2]),
        nr::MREMAP => mm::mremap(p, a[0], a[1], a[2], a[3], a[4]),
        nr::MSYNC => mm::msync(p, a[0], a[1]),
        nr::MADVISE => mm::madvise(p, a[0], a[1], a[2]),
        nr::MLOCK | nr::MUNLOCK | nr::MLOCKALL | nr::MUNLOCKALL => 0,
        nr::PRLIMIT64 => task::prlimit64(p, a[0], a[1], a[2], a[3]),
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

/// `rt_sigaction(sig, act, oldact)`.
fn rt_sigaction(p: &mut Process, sig: u64, act: u64, old: u64) -> i64 {
    if sig == 0 || sig > u64::from(signal::NSIG) {
        return EINVAL;
    }
    let sig = sig as u8;
    let idx = usize::from(sig - 1);
    let previous = p.sig.actions[idx];
    if act != 0 {
        if signal::bit(sig) & UNBLOCKABLE != 0 {
            return EINVAL;
        }
        let new = match read_guest(p, act, 24) {
            Ok(b) => Sigaction::from_bytes(&b),
            Err(e) => return e,
        };
        p.sig.actions[idx] = new;
        p.sync_sigactions();
        if new.handler == 1
            || (new.handler == 0 && signal::default_action(sig) == signal::Default::Ignore)
        {
            // Setting SIG_IGN discards a pending one.
            p.sig.discard(sig);
        }
    }
    write_if_nonnull(p, old, &previous.to_bytes())
}

/// `rt_sigprocmask(how, set, oldset)`.
fn rt_sigprocmask(p: &mut Process, how: u64, set: u64, old: u64) -> i64 {
    let previous = p.sig.mask;
    if set != 0 {
        let set = match read_guest(p, set, 8) {
            Ok(b) => u64::from_le_bytes(b.try_into().unwrap()),
            Err(e) => return e,
        };
        p.sig.mask = match how {
            0 => previous | set,
            1 => previous & !set,
            2 => set,
            _ => return EINVAL,
        } & !UNBLOCKABLE;
    }
    write_if_nonnull(p, old, &previous.to_le_bytes())
}
