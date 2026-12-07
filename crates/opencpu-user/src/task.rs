//! What the kernel keeps about a process besides its memory and files:
//! its credentials, resource limits, nice value, CPU time, job-control
//! state and `prctl` settings, with the system calls about them.
//!
//! - **Credentials** follow Linux's rules for an unprivileged user and
//!   for root (an effective user id of 0 stands for every capability):
//!   `setuid`, `setreuid`, `setresuid`, `setfsuid`, their group versions
//!   and `setgroups`. File system checks use the file system ids.
//! - **Resource limits** are inherited by children and kept across
//!   `execve`. Enforced: `RLIMIT_NOFILE` (every call that makes a
//!   descriptor), `RLIMIT_FSIZE` (`SIGXFSZ` and `EFBIG`), `RLIMIT_NPROC`
//!   (`fork` fails with `EAGAIN`), `RLIMIT_AS` (`mmap`, `brk`, `mremap`),
//!   `RLIMIT_STACK` (the size of the stack a new program gets) and
//!   `RLIMIT_CPU` (`SIGXCPU` every second past the soft limit, `SIGKILL`
//!   at the hard one). The others are kept and reported.
//! - **CPU time** is the host's time spent running a thread's slices
//!   (measured with its monotonic clock), counted as user time; system
//!   time is always zero. A reaped child's time, and its reaped
//!   children's, go to its parent's `RUSAGE_CHILDREN`.

use opencpu_interp::Memory;

use crate::errno::*;
use crate::fs::Who;
use crate::process::{Pid, Process, STACK_SIZE, UID};
use crate::signal::{self, NSIG};
use crate::syscall::{read_guest, write_if_nonnull, write_or_fault};

pub(crate) const RLIM_INFINITY: u64 = u64::MAX;
pub(crate) const RLIMIT_CPU: usize = 0;
pub(crate) const RLIMIT_FSIZE: usize = 1;
pub(crate) const RLIMIT_STACK: usize = 3;
pub(crate) const RLIMIT_NPROC: usize = 6;
pub(crate) const RLIMIT_NOFILE: usize = 7;
pub(crate) const RLIMIT_AS: usize = 9;
pub(crate) const RLIMIT_NICE: usize = 13;
pub(crate) const RLIMITS: usize = 16;
/// Largest `RLIMIT_NOFILE` (Linux's `fs.nr_open`).
pub(crate) const NR_OPEN: u64 = 1 << 20;

/// A process's user and group ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cred {
    pub ruid: u32,
    pub euid: u32,
    pub suid: u32,
    pub fsuid: u32,
    pub rgid: u32,
    pub egid: u32,
    pub sgid: u32,
    pub fsgid: u32,
    pub groups: Vec<u32>,
}

impl Cred {
    /// User `uid` in group `gid`, with that group as its only
    /// supplementary one.
    pub fn user(uid: u32, gid: u32) -> Cred {
        Cred {
            ruid: uid,
            euid: uid,
            suid: uid,
            fsuid: uid,
            rgid: gid,
            egid: gid,
            sgid: gid,
            fsgid: gid,
            groups: vec![gid],
        }
    }

    /// Whether the process acts with every capability (`CAP_SETUID`,
    /// `CAP_DAC_OVERRIDE`, `CAP_SYS_RESOURCE`…): its effective user is
    /// root.
    pub fn privileged(&self) -> bool {
        self.euid == 0
    }

    /// Who the file system sees.
    pub fn who(&self) -> Who {
        Who {
            uid: self.fsuid,
            gid: self.fsgid,
            groups: self.groups.clone(),
        }
    }

    /// The real ids, which `access` checks with.
    pub fn real(&self) -> Who {
        Who {
            uid: self.ruid,
            gid: self.rgid,
            groups: self.groups.clone(),
        }
    }
}

/// A change in a child that its parent has not collected with `wait`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Report {
    Stopped(u8),
    Continued,
}

/// Per-process state beyond memory and files.
#[derive(Clone, Debug)]
pub(crate) struct Task {
    pub cred: Cred,
    /// `(soft, hard)` for each resource.
    pub limits: [(u64, u64); RLIMITS],
    pub nice: i32,
    /// Scheduling policy (`SCHED_OTHER`…), kept and reported.
    pub policy: u32,
    /// CPU time of its threads, ended ones included (nanoseconds).
    pub cpu: i128,
    /// CPU time of its reaped children, theirs included.
    pub children_cpu: i128,
    /// Largest resident size seen (KiB), and its reaped children's.
    pub maxrss: u64,
    pub children_maxrss: u64,
    /// When it started (monotonic nanoseconds).
    pub start: i128,
    /// Its arguments, NUL-terminated (`/proc/PID/cmdline`).
    pub cmdline: Vec<u8>,
    /// The signal it gets when its parent dies (`PR_SET_PDEATHSIG`).
    pub pdeathsig: u8,
    /// Adopts its orphaned descendants (`PR_SET_CHILD_SUBREAPER`).
    pub subreaper: bool,
    pub dumpable: bool,
    pub no_new_privs: bool,
    /// Stopped by a signal (job control): none of its threads runs.
    pub stopped: bool,
    /// What its parent's `wait` has yet to report.
    pub report: Option<Report>,
    /// Seconds of CPU time at which the next `SIGXCPU` is due.
    pub xcpu_at: u64,
    /// Its last thread's name, kept for `/proc` once it has exited.
    pub comm: [u8; 16],
    /// The last resource limit that sent it a signal (`RLIMIT_CPU`,
    /// `RLIMIT_FSIZE`), for the host's exit report.
    pub limit_hit: Option<crate::process::Limit>,
    /// `RLIMIT_AS` refused it memory (`mmap`, `brk`, `mremap`).
    pub as_refused: bool,
}

impl Task {
    /// The first process: an ordinary user (uid and gid 1000) with
    /// Linux's default limits.
    pub fn new(start: i128) -> Task {
        let mut limits = [(RLIM_INFINITY, RLIM_INFINITY); RLIMITS];
        limits[RLIMIT_STACK] = (STACK_SIZE, RLIM_INFINITY);
        limits[4] = (0, RLIM_INFINITY); // RLIMIT_CORE
        limits[RLIMIT_NPROC] = (16384, 16384);
        limits[RLIMIT_NOFILE] = (1024, 4096);
        limits[8] = (8 << 20, 8 << 20); // RLIMIT_MEMLOCK
        limits[11] = (16384, 16384); // RLIMIT_SIGPENDING
        limits[12] = (819_200, 819_200); // RLIMIT_MSGQUEUE
        limits[RLIMIT_NICE] = (0, 0);
        limits[14] = (0, 0); // RLIMIT_RTPRIO
        Task {
            cred: Cred::user(UID as u32, UID as u32),
            limits,
            nice: 0,
            policy: 0,
            cpu: 0,
            children_cpu: 0,
            maxrss: 0,
            children_maxrss: 0,
            start,
            cmdline: Vec::new(),
            pdeathsig: 0,
            subreaper: false,
            dumpable: true,
            no_new_privs: false,
            stopped: false,
            report: None,
            xcpu_at: 0,
            comm: [0; 16],
            limit_hit: None,
            as_refused: false,
        }
    }

    /// What a child gets at `fork`: everything but the times, the parent-
    /// death signal, the subreaper flag and job-control state.
    pub fn fork(&self, start: i128) -> Task {
        Task {
            cpu: 0,
            children_cpu: 0,
            maxrss: self.maxrss,
            children_maxrss: 0,
            start,
            pdeathsig: 0,
            subreaper: false,
            stopped: false,
            report: None,
            xcpu_at: 0,
            limit_hit: None,
            as_refused: false,
            ..self.clone()
        }
    }

    pub fn limit(&self, resource: usize) -> u64 {
        self.limits[resource].0
    }

    /// The size of the stack a new program gets, from `RLIMIT_STACK`.
    pub fn stack_size(&self) -> u64 {
        match self.limit(RLIMIT_STACK) {
            RLIM_INFINITY => STACK_SIZE,
            n => n.clamp(128 << 10, 1 << 30) & !0xfff,
        }
    }
}

// ---- System calls ----------------------------------------------------------

/// `getrlimit`/`setrlimit`/`prlimit64(pid, resource, new, old)`. Raising a
/// hard limit needs privilege; another process's limits may be read or
/// set by a process of the same user.
pub(crate) fn prlimit64(p: &mut Process, pid: u64, resource: u64, new: u64, old: u64) -> i64 {
    let resource = resource as usize;
    if resource >= RLIMITS {
        return EINVAL;
    }
    let new = if new == 0 {
        None
    } else {
        match read_guest(p, new, 16) {
            Ok(b) => Some((
                u64::from_le_bytes(b[..8].try_into().unwrap()),
                u64::from_le_bytes(b[8..].try_into().unwrap()),
            )),
            Err(e) => return e,
        }
    };
    let me = p.task.cred.clone();
    let pid = if pid == 0 { p.pid } else { pid as Pid };
    let other = pid != p.pid;
    let Some(task) = p.task_of_mut(pid) else {
        return ESRCH;
    };
    if other && !me.privileged() && task.cred.ruid != me.ruid {
        return EPERM;
    }
    let previous = task.limits[resource];
    if let Some((cur, max)) = new {
        if cur > max {
            return EINVAL;
        }
        if max > previous.1 && !me.privileged() {
            return EPERM;
        }
        if resource == RLIMIT_NOFILE && max > NR_OPEN {
            return EPERM;
        }
        task.limits[resource] = (cur, max);
    }
    if new.is_some() && resource == RLIMIT_NOFILE {
        p.sync_fd_limit(pid);
    }
    let bytes = [previous.0.to_le_bytes(), previous.1.to_le_bytes()].concat();
    write_if_nonnull(p, old, &bytes)
}

/// `struct timeval` of `ns` nanoseconds.
fn timeval(ns: i128) -> [u8; 16] {
    let ns = ns.max(0);
    let sec = (ns / 1_000_000_000) as i64;
    let usec = (ns % 1_000_000_000 / 1000) as i64;
    let mut tv = [0u8; 16];
    tv[..8].copy_from_slice(&sec.to_le_bytes());
    tv[8..].copy_from_slice(&usec.to_le_bytes());
    tv
}

/// `struct rusage` (144 bytes) with this CPU time and maximum resident
/// size (KiB).
pub(crate) fn rusage(cpu: i128, maxrss: u64) -> [u8; 144] {
    let mut ru = [0u8; 144];
    ru[..16].copy_from_slice(&timeval(cpu));
    ru[32..40].copy_from_slice(&maxrss.to_le_bytes());
    ru
}

/// `getrusage(who, usage)`.
pub(crate) fn getrusage(p: &mut Process, host: &mut dyn crate::Host, who: i64, addr: u64) -> i64 {
    let ru = match who {
        0 => {
            let rss = p.resident_kib();
            p.task.maxrss = p.task.maxrss.max(rss);
            rusage(p.process_cpu(host), p.task.maxrss)
        }
        -1 => rusage(p.task.children_cpu, p.task.children_maxrss),
        1 => {
            let rss = p.resident_kib();
            rusage(p.thread_cpu(host), p.task.maxrss.max(rss))
        }
        _ => return EINVAL,
    };
    write_or_fault(p, addr, &ru, 0)
}

/// Clock ticks (`USER_HZ`, 100 a second) in `ns` nanoseconds.
fn ticks(ns: i128) -> i64 {
    (ns.max(0) / 10_000_000) as i64
}

/// `times(buf)`: the process's and its reaped children's times in ticks;
/// returns ticks since boot (the monotonic clock).
pub(crate) fn times(p: &mut Process, host: &mut dyn crate::Host, addr: u64) -> i64 {
    let cpu = p.process_cpu(host);
    let mut tms = [0u8; 32];
    tms[..8].copy_from_slice(&ticks(cpu).to_le_bytes());
    tms[16..24].copy_from_slice(&ticks(p.task.children_cpu).to_le_bytes());
    if write_if_nonnull(p, addr, &tms) != 0 {
        return EFAULT;
    }
    ticks(crate::events::monotonic(host)).max(1)
}

/// The CPU time on a CPU-time clock (`CLOCK_PROCESS_CPUTIME_ID`,
/// `CLOCK_THREAD_CPUTIME_ID`, or one made by `clock_getcpuclockid` /
/// `pthread_getcpuclockid` for a process or thread). `None` for other
/// clocks; `Err(EINVAL)` for a process or thread that does not exist.
pub(crate) fn cpu_clock(
    p: &mut Process,
    host: &mut dyn crate::Host,
    clock: i32,
) -> Option<Result<i128, i64>> {
    match clock {
        2 => return Some(Ok(p.process_cpu(host))),
        3 => return Some(Ok(p.thread_cpu(host))),
        c if c >= 0 => return None,
        _ => {}
    }
    // Linux's encoding: ~pid << 3, bit 2 for a thread, 2 for CPUCLOCK_SCHED.
    let id = !(clock >> 3) as Pid;
    let thread = clock & 4 != 0;
    if clock & 3 == 3 {
        return Some(Err(EINVAL));
    }
    Some(if thread {
        p.cpu_of_thread(host, id).ok_or(EINVAL)
    } else if id == 0 || id == p.pid {
        Ok(p.process_cpu(host))
    } else {
        p.task_of(id).map(|t| t.cpu).ok_or(EINVAL)
    })
}

/// `getpriority(which, who)`: 20 − the lowest nice value among the
/// processes named (the raw system call's convention; C libraries turn it
/// back into a nice value).
pub(crate) fn getpriority(p: &Process, which: u64, who: u64) -> i64 {
    match p.priority_targets(which, who) {
        Ok(pids) => {
            let best = pids
                .iter()
                .filter_map(|&pid| p.task_of(pid).map(|t| t.nice))
                .min();
            best.map_or(ESRCH, |nice| 20 - i64::from(nice))
        }
        Err(e) => e,
    }
}

/// `setpriority(which, who, nice)`. Lowering a nice value (raising the
/// priority) needs privilege or `RLIMIT_NICE`.
pub(crate) fn setpriority(p: &mut Process, which: u64, who: u64, nice: i64) -> i64 {
    let pids = match p.priority_targets(which, who) {
        Ok(pids) => pids,
        Err(e) => return e,
    };
    if pids.is_empty() {
        return ESRCH;
    }
    let nice = nice.clamp(-20, 19) as i32;
    let me = p.task.cred.clone();
    let rlimit_nice = p.task.limit(RLIMIT_NICE);
    for pid in pids {
        let Some(task) = p.task_of_mut(pid) else {
            continue;
        };
        if !me.privileged() && task.cred.ruid != me.euid && task.cred.euid != me.euid {
            return EPERM;
        }
        if nice < task.nice && !me.privileged() && (20 - nice) as u64 > rlimit_nice {
            return EACCES;
        }
        task.nice = nice;
    }
    0
}

/// `prctl(option, arg2, …)`: process names, the parent-death signal,
/// child subreapers, the dumpable flag, `no_new_privs` and timer slack.
/// Other options fail with `EINVAL`, as unknown ones do on Linux.
pub(crate) fn prctl(p: &mut Process, option: u64, arg2: u64, a: [u64; 6]) -> i64 {
    const PR_SET_PDEATHSIG: u64 = 1;
    const PR_GET_PDEATHSIG: u64 = 2;
    const PR_GET_DUMPABLE: u64 = 3;
    const PR_SET_DUMPABLE: u64 = 4;
    const PR_SET_NAME: u64 = 15;
    const PR_GET_NAME: u64 = 16;
    const PR_SET_TIMERSLACK: u64 = 29;
    const PR_GET_TIMERSLACK: u64 = 30;
    const PR_SET_CHILD_SUBREAPER: u64 = 36;
    const PR_GET_CHILD_SUBREAPER: u64 = 37;
    const PR_SET_NO_NEW_PRIVS: u64 = 38;
    const PR_GET_NO_NEW_PRIVS: u64 = 39;
    match option {
        PR_SET_PDEATHSIG => {
            if arg2 > u64::from(NSIG) {
                return EINVAL;
            }
            p.task.pdeathsig = arg2 as u8;
            0
        }
        PR_GET_PDEATHSIG => {
            let sig = u32::from(p.task.pdeathsig);
            write_or_fault(p, arg2, &sig.to_le_bytes(), 0)
        }
        PR_GET_DUMPABLE => i64::from(p.task.dumpable),
        PR_SET_DUMPABLE => match arg2 {
            0 | 1 => {
                p.task.dumpable = arg2 == 1;
                0
            }
            _ => EINVAL,
        },
        PR_SET_NAME => {
            // Up to 16 bytes or a NUL, as `strncpy_from_user` reads it.
            let mut name = Vec::new();
            for i in 0..16 {
                let mut b = [0u8];
                if p.mem.read(arg2 + i, &mut b).is_err() {
                    return EFAULT;
                }
                if b[0] == 0 {
                    break;
                }
                name.push(b[0]);
            }
            p.set_comm(&name);
            0
        }
        PR_GET_NAME => {
            let comm = p.comm;
            write_or_fault(p, arg2, &comm, 0)
        }
        PR_SET_TIMERSLACK => 0,
        PR_GET_TIMERSLACK => 50_000,
        PR_SET_CHILD_SUBREAPER => {
            p.task.subreaper = arg2 != 0;
            0
        }
        PR_GET_CHILD_SUBREAPER => {
            let on = u32::from(p.task.subreaper);
            write_or_fault(p, arg2, &on.to_le_bytes(), 0)
        }
        PR_SET_NO_NEW_PRIVS => {
            if arg2 != 1 || a[2] != 0 || a[3] != 0 || a[4] != 0 {
                return EINVAL;
            }
            p.task.no_new_privs = true;
            0
        }
        PR_GET_NO_NEW_PRIVS => {
            if arg2 != 0 || a[2] != 0 || a[3] != 0 || a[4] != 0 {
                return EINVAL;
            }
            i64::from(p.task.no_new_privs)
        }
        _ => EINVAL,
    }
}

/// `sched_setaffinity(pid, size, mask)`: there is one CPU, so the mask
/// must include CPU 0.
pub(crate) fn sched_setaffinity(p: &mut Process, pid: u64, size: u64, mask: u64) -> i64 {
    if pid != 0 && p.task_of(pid as Pid).is_none() {
        return ESRCH;
    }
    if size == 0 {
        return EINVAL;
    }
    match read_guest(p, mask, size.min(1024)) {
        Ok(bytes) if bytes[0] & 1 != 0 => 0,
        Ok(_) => EINVAL,
        Err(e) => e,
    }
}

/// `sched_setscheduler(pid, policy, param)`: `SCHED_OTHER`, `SCHED_BATCH`
/// and `SCHED_IDLE` (priority 0) for anyone; the real-time policies need
/// privilege (or `RLIMIT_RTPRIO`). Kept and reported only: there is one
/// scheduler.
pub(crate) fn sched_setscheduler(p: &mut Process, pid: u64, policy: u64, param: u64) -> i64 {
    let prio = match read_guest(p, param, 4) {
        Ok(b) => i32::from_le_bytes(b.try_into().unwrap()),
        Err(e) => return e,
    };
    let policy = policy & !0x4000_0000; // SCHED_RESET_ON_FORK
    let ok = match policy {
        0 | 3 | 5 => prio == 0,
        1 | 2 => (1..=99).contains(&prio),
        _ => false,
    };
    if !ok {
        return EINVAL;
    }
    let privileged = p.task.cred.privileged();
    let rtprio = p.task.limit(14);
    let pid = if pid == 0 { p.pid } else { pid as Pid };
    let Some(task) = p.task_of_mut(pid) else {
        return ESRCH;
    };
    if matches!(policy, 1 | 2) && !privileged && prio as u64 > rtprio {
        return EPERM;
    }
    task.policy = policy as u32;
    0
}

// ---- Credentials -------------------------------------------------------------

/// Which ids a `set*id` call changes: real, effective, saved, file system.
fn ids(cred: &mut Cred, group: bool) -> [&mut u32; 4] {
    if group {
        [
            &mut cred.rgid,
            &mut cred.egid,
            &mut cred.sgid,
            &mut cred.fsgid,
        ]
    } else {
        [
            &mut cred.ruid,
            &mut cred.euid,
            &mut cred.suid,
            &mut cred.fsuid,
        ]
    }
}

/// `setuid`/`setgid(id)`: with privilege, every id; otherwise the
/// effective (and file system) id, to the real or saved one.
pub(crate) fn setid(p: &mut Process, id: u64, group: bool) -> i64 {
    let id = id as u32;
    if id == u32::MAX {
        return EINVAL;
    }
    let privileged = p.task.cred.privileged();
    let [r, e, s, fs] = ids(&mut p.task.cred, group);
    if privileged {
        (*r, *e, *s, *fs) = (id, id, id, id);
    } else if id == *r || id == *s {
        (*e, *fs) = (id, id);
    } else {
        return EPERM;
    }
    0
}

/// `setreuid`/`setregid(real, effective)`, −1 leaving one unchanged.
pub(crate) fn setreid(p: &mut Process, real: u64, effective: u64, group: bool) -> i64 {
    let (real, effective) = (real as u32, effective as u32);
    let privileged = p.task.cred.privileged();
    let [r, e, s, fs] = ids(&mut p.task.cred, group);
    let (old_r, old_e) = (*r, *e);
    if !privileged {
        if real != u32::MAX && real != old_r && real != old_e {
            return EPERM;
        }
        if effective != u32::MAX && effective != old_r && effective != old_e && effective != *s {
            return EPERM;
        }
    }
    if real != u32::MAX {
        *r = real;
    }
    if effective != u32::MAX {
        *e = effective;
    }
    // The saved id follows the effective one when the real id is set, or
    // the effective one is set to something but the old real id.
    if real != u32::MAX || (effective != u32::MAX && effective != old_r) {
        *s = *e;
    }
    *fs = *e;
    0
}

/// `setresuid`/`setresgid(real, effective, saved)`: without privilege,
/// each new id must be one of the current three.
pub(crate) fn setresid(p: &mut Process, new: [u64; 3], group: bool) -> i64 {
    let new = new.map(|v| v as u32);
    let privileged = p.task.cred.privileged();
    let [r, e, s, fs] = ids(&mut p.task.cred, group);
    let current = [*r, *e, *s];
    if !privileged
        && new
            .iter()
            .any(|&id| id != u32::MAX && !current.contains(&id))
    {
        return EPERM;
    }
    for (slot, id) in [r, e, s].into_iter().zip(new) {
        if id != u32::MAX {
            *slot = id;
        }
    }
    *fs = current[1];
    if new[1] != u32::MAX {
        *fs = new[1];
    }
    0
}

/// `getresuid`/`getresgid(real, effective, saved)`.
pub(crate) fn getresid(p: &mut Process, addrs: [u64; 3], group: bool) -> i64 {
    let c = &p.task.cred;
    let values = if group {
        [c.rgid, c.egid, c.sgid]
    } else {
        [c.ruid, c.euid, c.suid]
    };
    for (addr, v) in addrs.into_iter().zip(values) {
        if write_or_fault(p, addr, &v.to_le_bytes(), 0) != 0 {
            return EFAULT;
        }
    }
    0
}

/// `setfsuid`/`setfsgid(id)`: returns the old file system id, whether or
/// not it changed (to one of the process's ids, or anything with
/// privilege).
pub(crate) fn setfsid(p: &mut Process, id: u64, group: bool) -> i64 {
    let id = id as u32;
    let privileged = p.task.cred.privileged();
    let [r, e, s, fs] = ids(&mut p.task.cred, group);
    let old = *fs;
    if id != u32::MAX && (privileged || [*r, *e, *s, *fs].contains(&id)) {
        *fs = id;
    }
    i64::from(old)
}

/// `getgroups(size, list)`.
pub(crate) fn getgroups(p: &mut Process, size: u64, list: u64) -> i64 {
    let groups = p.task.cred.groups.clone();
    match size as i32 {
        0 => groups.len() as i64,
        n if n < 0 => EINVAL,
        n if (n as usize) < groups.len() => EINVAL,
        _ => {
            let bytes: Vec<u8> = groups.iter().flat_map(|g| g.to_le_bytes()).collect();
            write_or_fault(p, list, &bytes, groups.len() as i64)
        }
    }
}

/// `setgroups(size, list)`: privileged only.
pub(crate) fn setgroups(p: &mut Process, size: u64, list: u64) -> i64 {
    if !p.task.cred.privileged() {
        return EPERM;
    }
    if size > 65536 {
        return EINVAL;
    }
    let bytes = match read_guest(p, list, size * 4) {
        Ok(b) => b,
        Err(e) if size > 0 => return e,
        Err(_) => Vec::new(),
    };
    let mut groups: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    groups.sort_unstable();
    groups.dedup();
    p.task.cred.groups = groups;
    0
}

/// Signals a stop signal's default action stops on: `SIGTSTP`, `SIGTTIN`
/// and `SIGTTOU` are dropped for a process group with no parent outside
/// it in its session (an orphaned group), which nobody would continue.
pub(crate) fn tty_stop(sig: u8) -> bool {
    matches!(sig, signal::SIGTSTP | signal::SIGTTIN | signal::SIGTTOU)
}

// ---- Snapshots ----------------------------------------------------------------

use crate::process::Limit;
use crate::snapshot::{Reader, Result as SnapResult, SnapshotError, Writer};

impl Task {
    pub(crate) fn save(&self, w: &mut Writer) {
        let c = &self.cred;
        for id in [
            c.ruid, c.euid, c.suid, c.fsuid, c.rgid, c.egid, c.sgid, c.fsgid,
        ] {
            w.u32(id);
        }
        w.usize(c.groups.len());
        for &g in &c.groups {
            w.u32(g);
        }
        for (cur, max) in self.limits {
            w.u64(cur);
            w.u64(max);
        }
        w.u32(self.nice as u32);
        w.u32(self.policy);
        w.i128(self.cpu);
        w.i128(self.children_cpu);
        w.u64(self.maxrss);
        w.u64(self.children_maxrss);
        w.i128(self.start);
        w.bytes(&self.cmdline);
        w.u8(self.pdeathsig);
        w.bool(self.subreaper);
        w.bool(self.dumpable);
        w.bool(self.no_new_privs);
        w.bool(self.stopped);
        match self.report {
            None => w.u8(0),
            Some(Report::Stopped(sig)) => {
                w.u8(1);
                w.u8(sig);
            }
            Some(Report::Continued) => w.u8(2),
        }
        w.u64(self.xcpu_at);
        w.buf.extend_from_slice(&self.comm);
        w.u8(match self.limit_hit {
            None => 0,
            Some(Limit::Cpu) => 1,
            Some(Limit::FileSize) => 2,
            Some(Limit::Memory) => 3,
        });
        w.bool(self.as_refused);
    }

    pub(crate) fn load(r: &mut Reader) -> SnapResult<Task> {
        let mut ids = [0u32; 8];
        for id in &mut ids {
            *id = r.u32()?;
        }
        let mut groups = Vec::new();
        for _ in 0..r.len()? {
            groups.push(r.u32()?);
        }
        let mut limits = [(0, 0); RLIMITS];
        for limit in &mut limits {
            *limit = (r.u64()?, r.u64()?);
        }
        Ok(Task {
            cred: Cred {
                ruid: ids[0],
                euid: ids[1],
                suid: ids[2],
                fsuid: ids[3],
                rgid: ids[4],
                egid: ids[5],
                sgid: ids[6],
                fsgid: ids[7],
                groups,
            },
            limits,
            nice: r.u32()? as i32,
            policy: r.u32()?,
            cpu: r.i128()?,
            children_cpu: r.i128()?,
            maxrss: r.u64()?,
            children_maxrss: r.u64()?,
            start: r.i128()?,
            cmdline: r.bytes()?,
            pdeathsig: r.u8()?,
            subreaper: r.bool()?,
            dumpable: r.bool()?,
            no_new_privs: r.bool()?,
            stopped: r.bool()?,
            report: match r.u8()? {
                0 => None,
                1 => Some(Report::Stopped(r.u8()?)),
                2 => Some(Report::Continued),
                _ => return Err(SnapshotError::Format("bad job report".into())),
            },
            xcpu_at: r.u64()?,
            comm: r.array::<16>()?,
            limit_hit: match r.u8()? {
                0 => None,
                1 => Some(Limit::Cpu),
                2 => Some(Limit::FileSize),
                3 => Some(Limit::Memory),
                _ => return Err(SnapshotError::Format("bad limit".into())),
            },
            as_refused: r.bool()?,
        })
    }
}
