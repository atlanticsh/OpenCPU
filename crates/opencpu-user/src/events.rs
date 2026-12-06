//! Event descriptors and waiting on many descriptors at once: `eventfd`,
//! `timerfd`, `signalfd`, `epoll`, `ppoll`, `pselect6`, and
//! `rt_sigtimedwait`.
//!
//! Every descriptor kind answers one question, [`readiness`]: which of
//! `POLLIN`, `POLLOUT`, `POLLHUP`… hold now. The waiting calls ask it for
//! each descriptor; when nothing is ready they block and are retried, like
//! every waiting call here. A wait on a timer tells the host when to wake
//! up ([`Process::timer_deadline`]).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use opencpu_interp::Memory;

use crate::errno::*;
use crate::fd::{Description, O_CLOEXEC, O_NONBLOCK, Target};
use crate::files::tty_ready;
use crate::host::Host;
use crate::pipe;
use crate::process::Process;
use crate::signal::UNBLOCKABLE;
use crate::syscall::{BlockReason, SyscallResult, read_guest, write_or_fault};

pub(crate) const POLLIN: u32 = 0x1;
pub(crate) const POLLPRI: u32 = 0x2;
pub(crate) const POLLOUT: u32 = 0x4;
pub(crate) const POLLERR: u32 = 0x8;
pub(crate) const POLLHUP: u32 = 0x10;
pub(crate) const POLLNVAL: u32 = 0x20;
pub(crate) const POLLRDHUP: u32 = 0x2000;

const EPOLLEXCLUSIVE: u32 = 1 << 28;
const EPOLLWAKEUP: u32 = 1 << 29;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;
/// `struct epoll_event` on RISC-V: `u32 events`, padding, `u64 data`.
const EPOLL_EVENT_SIZE: u64 = 16;

const EFD_SEMAPHORE: u64 = 1;
const TFD_TIMER_ABSTIME: u64 = 1;
const TFD_TIMER_CANCEL_ON_SET: u64 = 2;
/// `struct signalfd_siginfo`.
const SIGNALFD_INFO_SIZE: usize = 128;

const EPERM: i64 = -1;
const ELOOP: i64 = -40;

// ---- Clocks ----------------------------------------------------------

/// Nanoseconds on the host's monotonic clock.
pub(crate) fn monotonic(host: &mut dyn Host) -> i128 {
    now(host, 1)
}

/// Nanoseconds on `clock`: real time for `CLOCK_REALTIME` (and its alarm
/// variant), monotonic time otherwise (`CLOCK_MONOTONIC`, `CLOCK_BOOTTIME`).
pub(crate) fn now(host: &mut dyn Host, clock: i32) -> i128 {
    let id = if matches!(clock, 0 | 8) { 0 } else { 1 };
    host.clock(id)
        .map_or(0, |(s, ns)| i128::from(s) * 1_000_000_000 + i128::from(ns))
}

/// `true` for the clocks timers can use.
pub(crate) fn timer_clock(clock: i32) -> bool {
    matches!(clock, 0 | 1 | 7 | 8 | 9)
}

/// The monotonic deadline for time `t` on `clock`, absolute or relative.
pub(crate) fn deadline(host: &mut dyn Host, clock: i32, t: i128, absolute: bool) -> i128 {
    let mono = monotonic(host);
    if !absolute {
        mono + t
    } else {
        mono + (t - now(host, clock))
    }
}

/// A `struct timespec` in guest memory, as nanoseconds; `EINVAL` if
/// malformed.
pub(crate) fn read_timespec(p: &mut Process, addr: u64) -> Result<i128, i64> {
    let ts = read_guest(p, addr, 16)?;
    let sec = i64::from_le_bytes(ts[0..8].try_into().unwrap());
    let nsec = i64::from_le_bytes(ts[8..16].try_into().unwrap());
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(EINVAL);
    }
    Ok(i128::from(sec) * 1_000_000_000 + i128::from(nsec))
}

/// Nanoseconds as a `struct timespec`.
pub(crate) fn timespec(ns: i128) -> [u8; 16] {
    let ns = ns.max(0);
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&((ns / 1_000_000_000) as i64).to_le_bytes());
    b[8..16].copy_from_slice(&((ns % 1_000_000_000) as i64).to_le_bytes());
    b
}

// ---- Descriptor kinds ---------------------------------------------------

/// An `eventfd` counter.
#[derive(Debug)]
pub(crate) struct EventFd {
    pub count: u64,
    pub semaphore: bool,
    pub generation: u64,
}

/// A `timerfd`: expirations are counted from the deadlines that passed.
#[derive(Debug)]
pub(crate) struct TimerFd {
    pub clock: i32,
    /// Next expiry, in monotonic nanoseconds; `None` when disarmed.
    pub next: Option<i128>,
    /// Period, 0 for a one-shot timer.
    pub interval: i128,
    /// Expirations not read yet.
    pub expired: u64,
    pub generation: u64,
}

impl TimerFd {
    /// Counts the expirations up to `now`.
    pub fn update(&mut self, now: i128) {
        let Some(next) = self.next else {
            return;
        };
        if now < next {
            return;
        }
        let n = if self.interval > 0 {
            let n = (now - next) / self.interval + 1;
            self.next = Some(next + n * self.interval);
            n as u64
        } else {
            self.next = None;
            1
        };
        self.expired = self.expired.saturating_add(n);
        self.generation += 1;
    }
}

/// A `signalfd`: the signals it reads.
#[derive(Debug)]
pub(crate) struct SignalFd {
    pub mask: u64,
}

/// An `epoll` instance: the descriptions it watches, by descriptor number.
/// A watch goes away with its description (every descriptor of it
/// closed), as on Linux.
#[derive(Debug, Default)]
pub(crate) struct Epoll {
    entries: BTreeMap<i32, Interest>,
}

#[derive(Clone, Debug)]
struct Interest {
    description: Weak<RefCell<Description>>,
    events: u32,
    data: u64,
    /// For edge-triggered watches: what was ready, and the descriptor's
    /// change count, when last looked at.
    last_mask: u32,
    last_generation: u64,
}

/// What [`readiness`] found.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ready {
    /// `POLL*` bits that hold now.
    pub mask: u32,
    /// Changes so far, for edge-triggered `epoll`.
    pub generation: u64,
    /// Not readable until the host has input (a terminal).
    pub host: bool,
    /// When a timer behind it expires next (monotonic nanoseconds).
    pub wake: Option<i128>,
}

impl Ready {
    fn merge(&mut self, other: Ready) {
        self.host |= other.host;
        self.wake = match (self.wake, other.wake) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
}

/// Which `POLL*` conditions hold for `target`. Regular files are always
/// readable and writable.
pub(crate) fn readiness(
    p: &mut Process,
    host: &mut dyn Host,
    target: &Target,
    depth: u32,
) -> Result<Ready, i64> {
    let mut r = Ready::default();
    match target {
        Target::Node(_) => r.mask = POLLIN | POLLOUT,
        Target::Pipe(end) => {
            let b = end.buffer.borrow();
            r.generation = b.generation;
            r.mask = if end.write {
                write_side(&b)
            } else {
                read_side(&b)
            };
        }
        Target::Socket(s) => {
            let s = s.borrow();
            r.generation = s.generation;
            if let Some(handle) = s.remote() {
                // On the host's network: the host knows.
                let st = host.net_poll(handle);
                let out = if st.writable { POLLOUT } else { 0 };
                r.mask = if st.error != 0 {
                    POLLIN | POLLOUT | POLLERR | POLLHUP | POLLRDHUP
                } else if s.kind == crate::socket::Kind::Dgram {
                    out | if st.readable || s.datagrams() > 0 {
                        POLLIN
                    } else {
                        0
                    }
                } else if !st.connected {
                    0 // still opening
                } else {
                    out | if st.readable { POLLIN } else { 0 } | if st.hup { POLLRDHUP } else { 0 }
                };
            } else if s.is_listening() {
                // Readable when a connection waits for accept.
                r.mask = if s.pending() > 0 { POLLIN } else { 0 };
            } else if s.kind == crate::socket::Kind::Dgram {
                r.mask = POLLOUT | if s.datagrams() > 0 { POLLIN } else { 0 };
            } else if let Some(stream) = &s.stream {
                let mut changes = s.generation;
                let rx = match &stream.rx {
                    Some(rx) => {
                        let b = rx.end.buffer.borrow();
                        changes += b.generation;
                        let m = read_side(&b);
                        if m & POLLHUP != 0 {
                            (m & !POLLHUP) | POLLIN | POLLRDHUP
                        } else {
                            m
                        }
                    }
                    None => POLLIN | POLLRDHUP,
                };
                let (tx, peer_gone) = match &stream.tx {
                    Some(tx) => {
                        let b = tx.end.buffer.borrow();
                        changes += b.generation;
                        (
                            POLLOUT * u32::from(b.data.len() < pipe::CAPACITY || b.readers == 0),
                            b.readers == 0,
                        )
                    }
                    None => (0, true),
                };
                r.mask = rx | tx;
                if rx & POLLRDHUP != 0 && peer_gone {
                    r.mask |= POLLHUP;
                }
                r.generation = changes;
            } else {
                // Not connected: writes would fail at once.
                r.mask = POLLOUT;
            }
        }
        Target::Host(host_fd) => {
            r.mask = POLLOUT;
            if !host.is_tty(*host_fd) {
                r.mask |= POLLIN;
            } else {
                match tty_ready(p, host) {
                    Ok(true) => r.mask |= POLLIN,
                    Ok(false) => r.host = true,
                    Err(SyscallResult::Return(e)) => return Err(e),
                    Err(_) => r.host = true,
                }
            }
        }
        Target::EventFd(e) => {
            let e = e.borrow();
            r.generation = e.generation;
            if e.count > 0 {
                r.mask |= POLLIN;
            }
            if e.count < u64::MAX - 1 {
                r.mask |= POLLOUT;
            }
        }
        Target::TimerFd(t) => {
            let mut t = t.borrow_mut();
            t.update(monotonic(host));
            r.generation = t.generation;
            if t.expired > 0 {
                r.mask = POLLIN;
            }
            r.wake = t.next;
        }
        Target::SignalFd(s) => {
            if p.sig.pending & s.borrow().mask != 0 {
                r.mask = POLLIN;
            }
        }
        Target::Inotify(i) => {
            let i = i.borrow();
            r.generation = i.generation;
            if i.readable() {
                r.mask = POLLIN;
            }
        }
        Target::Pty(end) => {
            let t = end.pty.borrow();
            r.generation = t.generation;
            r.mask = if end.master {
                let mut m = POLLOUT;
                if !t.to_master.is_empty() {
                    m |= POLLIN;
                }
                if t.slave_opened && t.slaves == 0 {
                    m |= POLLHUP;
                }
                m
            } else if t.hung_up {
                POLLIN | POLLOUT | POLLHUP
            } else {
                let mut m = 0;
                if t.tty.available() > 0 {
                    m |= POLLIN;
                }
                if t.to_master.len() < crate::pty::CAPACITY {
                    m |= POLLOUT;
                }
                m
            };
        }
        Target::Epoll(ep) => {
            if depth < 4 {
                let (events, inner) = collect(p, host, ep, 1, false, depth + 1)?;
                if !events.is_empty() {
                    r.mask = POLLIN;
                }
                r.merge(inner);
            }
        }
    }
    Ok(r)
}

fn read_side(b: &pipe::Buffer) -> u32 {
    let mut m = 0;
    if !b.data.is_empty() {
        m |= POLLIN;
    }
    if b.writers == 0 {
        m |= POLLHUP;
    }
    m
}

fn write_side(b: &pipe::Buffer) -> u32 {
    if b.readers == 0 {
        POLLERR
    } else if b.data.len() < pipe::CAPACITY {
        POLLOUT
    } else {
        0
    }
}

/// The ready events of `ep`, at most `max` of them, as `(events, data)`.
/// With `consume`, edge-triggered and one-shot watches record that they
/// reported (an `epoll_wait`); without, nothing changes (asking whether an
/// `epoll` descriptor is readable). Also returns what waiting would need.
fn collect(
    p: &mut Process,
    host: &mut dyn Host,
    ep: &Rc<RefCell<Epoll>>,
    max: usize,
    consume: bool,
    depth: u32,
) -> Result<(Vec<(u32, u64)>, Ready), i64> {
    // A copy: checking a watched epoll must not borrow this one again.
    let entries: Vec<(i32, Interest)> = ep
        .borrow()
        .entries
        .iter()
        .map(|(&fd, i)| (fd, i.clone()))
        .collect();
    let mut out = Vec::new();
    let mut waiting = Ready::default();
    let mut updates = Vec::new();
    let mut dead = Vec::new();
    for (fd, interest) in entries {
        let Some(description) = interest.description.upgrade() else {
            dead.push(fd);
            continue;
        };
        let target = description.borrow().target.clone();
        let ready = readiness(p, host, &target, depth)?;
        waiting.merge(ready);
        let wanted = (interest.events & 0xffff) | POLLERR | POLLHUP;
        let mut report = ready.mask & wanted;
        if interest.events & 0xffff == 0 && interest.events & EPOLLONESHOT != 0 {
            report = 0; // a one-shot watch that already fired
        }
        if interest.events & EPOLLET != 0
            && report & !interest.last_mask == 0
            && ready.generation == interest.last_generation
        {
            report = 0; // nothing new since the last report
        }
        if report != 0 && out.len() >= max {
            continue; // reported next time
        }
        if consume {
            updates.push((fd, ready.mask, ready.generation, report != 0));
        }
        if report != 0 {
            out.push((report, interest.data));
        }
    }
    let mut ep = ep.borrow_mut();
    for fd in dead {
        ep.entries.remove(&fd);
    }
    for (fd, mask, generation, reported) in updates {
        if let Some(i) = ep.entries.get_mut(&fd) {
            i.last_mask = mask;
            i.last_generation = generation;
            if reported && i.events & EPOLLONESHOT != 0 {
                i.events &= !0xffff;
            }
        }
    }
    Ok((out, waiting))
}

// ---- Waiting ---------------------------------------------------------

/// Nothing is ready: block until something may be, or report that the
/// timeout (`None` = forever) has passed (`Ok`).
fn wait(
    p: &mut Process,
    host: &mut dyn Host,
    timeout: Option<i128>,
    ready: Ready,
) -> Result<(), SyscallResult> {
    if let Some(ns) = timeout {
        if ns <= 0 {
            return Ok(());
        }
        if let SyscallResult::Return(_) = p.sys_sleep(host, ns, false) {
            p.wake_hint = None;
            return Ok(());
        }
    }
    p.wake_hint = ready.wake;
    Err(SyscallResult::Block(if ready.host {
        BlockReason::HostInput
    } else {
        BlockReason::Retry
    }))
}

/// Something was ready: the wait is over.
fn done(p: &mut Process) {
    p.sleep_until = None;
    p.wake_hint = None;
}

/// The signal mask a `ppoll`/`pselect6`/`epoll_pwait` waits with: if a
/// signal it lets through is pending, the call fails with `EINTR` and the
/// handler runs with that mask (as `rt_sigsuspend` does).
fn wait_mask(p: &mut Process, mask: Option<u64>) -> Result<(), SyscallResult> {
    let Some(mask) = mask else {
        return Ok(());
    };
    let old = p.sig.mask;
    p.sig.mask = mask & !UNBLOCKABLE;
    if p.sig.next_deliverable().is_some() {
        p.suspend_mask = Some(old);
        done(p);
        return Err(SyscallResult::Return(EINTR));
    }
    p.sig.mask = old;
    Ok(())
}

fn read_mask(p: &mut Process, addr: u64) -> Result<Option<u64>, i64> {
    if addr == 0 {
        return Ok(None);
    }
    let b = read_guest(p, addr, 8)?;
    Ok(Some(u64::from_le_bytes(b.try_into().unwrap())))
}

/// The target of descriptor `fd`.
fn target_of(p: &Process, fd: i32) -> Option<Target> {
    Some(p.fds.get(fd)?.borrow().target.clone())
}

/// `ppoll(fds, nfds, timeout, sigmask)`.
pub(crate) fn ppoll(
    p: &mut Process,
    host: &mut dyn Host,
    fds: u64,
    nfds: u64,
    timeout: u64,
    sigmask: u64,
) -> Result<i64, SyscallResult> {
    if nfds > 1024 {
        return Err(EINVAL.into());
    }
    let mask = read_mask(p, sigmask)?;
    wait_mask(p, mask)?;
    let mut entries = read_guest(p, fds, nfds * 8)?;
    let mut ready = 0;
    let mut waiting = Ready::default();
    for entry in entries.as_chunks_mut::<8>().0 {
        let fd = i32::from_le_bytes(entry[0..4].try_into().unwrap());
        let events = u32::from(u16::from_le_bytes(entry[4..6].try_into().unwrap()));
        let revents = if fd < 0 {
            0
        } else {
            match target_of(p, fd) {
                None => POLLNVAL,
                Some(target) => {
                    let r = readiness(p, host, &target, 0)?;
                    waiting.merge(r);
                    r.mask & (events | POLLERR | POLLHUP)
                }
            }
        };
        entry[6..8].copy_from_slice(&(revents as u16).to_le_bytes());
        if revents != 0 {
            ready += 1;
        }
    }
    let timeout = if timeout == 0 {
        None
    } else {
        Some(read_timespec(p, timeout)?)
    };
    if ready == 0 {
        wait(p, host, timeout, waiting)?;
    }
    done(p);
    Ok(write_or_fault(p, fds, &entries, ready))
}

/// `pselect6(nfds, readfds, writefds, exceptfds, timeout, sigmask)`.
pub(crate) fn pselect6(
    p: &mut Process,
    host: &mut dyn Host,
    a: [u64; 6],
) -> Result<i64, SyscallResult> {
    let nfds = a[0] as usize;
    if nfds > 1024 {
        return Err(EINVAL.into());
    }
    // sigmask points to { const sigset_t *ss; size_t ss_len }.
    let mask = if a[5] == 0 {
        None
    } else {
        let ptr = read_guest(p, a[5], 8)?;
        read_mask(p, u64::from_le_bytes(ptr.try_into().unwrap()))?
    };
    wait_mask(p, mask)?;
    let words = nfds.div_ceil(64);
    let mut sets = [Vec::new(), Vec::new(), Vec::new()];
    for (set, &addr) in sets.iter_mut().zip(&a[1..4]) {
        if addr != 0 {
            let b = read_guest(p, addr, words as u64 * 8)?;
            *set = b
                .chunks(8)
                .map(|w| u64::from_le_bytes(w.try_into().unwrap()))
                .collect();
        }
    }
    let wanted =
        |set: &Vec<u64>, fd: usize| set.get(fd / 64).is_some_and(|w| w >> (fd % 64) & 1 != 0);
    let mut out = [vec![0u64; words], vec![0u64; words], vec![0u64; words]];
    let mut count = 0;
    let mut waiting = Ready::default();
    for fd in 0..nfds {
        let asked = [0, 1, 2].map(|i| wanted(&sets[i], fd));
        if !asked.contains(&true) {
            continue;
        }
        let Some(target) = target_of(p, fd as i32) else {
            return Err(EBADF.into());
        };
        let r = readiness(p, host, &target, 0)?;
        waiting.merge(r);
        let hits = [
            r.mask & (POLLIN | POLLHUP | POLLERR) != 0,
            r.mask & (POLLOUT | POLLERR) != 0,
            r.mask & POLLPRI != 0,
        ];
        for i in 0..3 {
            if asked[i] && hits[i] {
                out[i][fd / 64] |= 1 << (fd % 64);
                count += 1;
            }
        }
    }
    let timeout = if a[4] == 0 {
        None
    } else {
        Some(read_timespec(p, a[4])?)
    };
    if count == 0 {
        wait(p, host, timeout, waiting)?;
    }
    done(p);
    for (set, &addr) in out.iter().zip(&a[1..4]) {
        if addr != 0 {
            let bytes: Vec<u8> = set.iter().flat_map(|w| w.to_le_bytes()).collect();
            if p.mem.write(addr, &bytes).is_err() {
                return Ok(EFAULT);
            }
        }
    }
    Ok(count)
}

// ---- epoll -----------------------------------------------------------

/// Installs a new description on `target` at the lowest free descriptor.
fn install(p: &mut Process, target: Target, flags: u64) -> i64 {
    let status = (flags as u32) & O_NONBLOCK | 2; // O_RDWR
    let d = Rc::new(RefCell::new(Description::new(target, status)));
    p.fds
        .alloc(d, flags as u32 & O_CLOEXEC != 0, 0)
        .map_or(EMFILE, i64::from)
}

/// `epoll_create1(flags)`.
pub(crate) fn epoll_create1(p: &mut Process, flags: u64) -> i64 {
    if flags & !u64::from(O_CLOEXEC) != 0 {
        return EINVAL;
    }
    install(p, Target::Epoll(Rc::default()), flags)
}

/// `epoll_ctl(epfd, op, fd, event)`.
pub(crate) fn epoll_ctl(p: &mut Process, epfd: i32, op: u64, fd: i32, event: u64) -> i64 {
    let Some(Target::Epoll(ep)) = target_of(p, epfd) else {
        return if p.fds.get(epfd).is_none() {
            EBADF
        } else {
            EINVAL
        };
    };
    let Some(description) = p.fds.get(fd) else {
        return EBADF;
    };
    if fd == epfd {
        return EINVAL;
    }
    let target = description.borrow().target.clone();
    match &target {
        Target::Node(ino) if !matches!(p.fs.node(*ino).kind, crate::fs::NodeKind::Device(_)) => {
            return EPERM;
        }
        Target::Epoll(inner) if Rc::ptr_eq(inner, &ep) || contains(inner, &ep, 0) => return ELOOP,
        _ => {}
    }
    let mut epoll = ep.borrow_mut();
    epoll
        .entries
        .retain(|_, i| i.description.strong_count() > 0);
    let present = epoll.entries.contains_key(&fd);
    let read_event = |p: &mut Process| -> Result<(u32, u64), i64> {
        let b = read_guest(p, event, EPOLL_EVENT_SIZE)?;
        Ok((
            u32::from_le_bytes(b[0..4].try_into().unwrap()),
            u64::from_le_bytes(b[8..16].try_into().unwrap()),
        ))
    };
    match op {
        EPOLL_CTL_ADD | EPOLL_CTL_MOD => {
            if (op == EPOLL_CTL_ADD) == present {
                return if present { EEXIST } else { ENOENT };
            }
            let (events, data) = match read_event(p) {
                Ok(e) => e,
                Err(e) => return e,
            };
            let events = events & !(EPOLLEXCLUSIVE | EPOLLWAKEUP);
            epoll.entries.insert(
                fd,
                Interest {
                    description: Rc::downgrade(&description),
                    events,
                    data,
                    last_mask: 0,
                    last_generation: u64::MAX,
                },
            );
            0
        }
        EPOLL_CTL_DEL => {
            if epoll.entries.remove(&fd).is_some() {
                0
            } else {
                ENOENT
            }
        }
        _ => EINVAL,
    }
}

/// `true` if `outer` watches `inner`, directly or through other epolls.
fn contains(outer: &Rc<RefCell<Epoll>>, inner: &Rc<RefCell<Epoll>>, depth: u32) -> bool {
    if depth > 4 {
        return true;
    }
    outer.borrow().entries.values().any(|i| {
        i.description
            .upgrade()
            .is_some_and(|d| match &d.borrow().target {
                Target::Epoll(e) => Rc::ptr_eq(e, inner) || contains(e, inner, depth + 1),
                _ => false,
            })
    })
}

/// `epoll_pwait(epfd, events, maxevents, timeout_ms, sigmask)` and
/// `epoll_pwait2` (timeout as a `timespec`).
pub(crate) fn epoll_pwait(
    p: &mut Process,
    host: &mut dyn Host,
    a: [u64; 6],
    timespec_timeout: bool,
) -> Result<i64, SyscallResult> {
    let (epfd, events, max) = (a[0] as i32, a[1], a[2] as i32);
    if max <= 0 {
        return Err(EINVAL.into());
    }
    let ep = match target_of(p, epfd) {
        Some(Target::Epoll(ep)) => ep,
        Some(_) => return Err(EINVAL.into()),
        None => return Err(EBADF.into()),
    };
    let mask = read_mask(p, a[4])?;
    wait_mask(p, mask)?;
    let (ready, waiting) = collect(p, host, &ep, max as usize, true, 0)?;
    if ready.is_empty() {
        let timeout = if timespec_timeout {
            if a[3] == 0 {
                None
            } else {
                Some(read_timespec(p, a[3])?)
            }
        } else {
            let ms = a[3] as i32;
            (ms >= 0).then(|| i128::from(ms) * 1_000_000)
        };
        wait(p, host, timeout, waiting)?;
        done(p);
        return Ok(0);
    }
    done(p);
    let mut out = Vec::with_capacity(ready.len() * EPOLL_EVENT_SIZE as usize);
    for (ev, data) in &ready {
        out.extend_from_slice(&ev.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&data.to_le_bytes());
    }
    Ok(write_or_fault(p, events, &out, ready.len() as i64))
}

// ---- eventfd, timerfd, signalfd -----------------------------------------

/// `eventfd2(initval, flags)`.
pub(crate) fn eventfd2(p: &mut Process, initval: u64, flags: u64) -> i64 {
    if flags & !(EFD_SEMAPHORE | u64::from(O_NONBLOCK | O_CLOEXEC)) != 0 {
        return EINVAL;
    }
    let e = EventFd {
        count: u64::from(initval as u32),
        semaphore: flags & EFD_SEMAPHORE != 0,
        generation: 0,
    };
    install(p, Target::EventFd(Rc::new(RefCell::new(e))), flags)
}

/// `timerfd_create(clockid, flags)`.
pub(crate) fn timerfd_create(p: &mut Process, clock: u64, flags: u64) -> i64 {
    if !timer_clock(clock as i32) || flags & !u64::from(O_NONBLOCK | O_CLOEXEC) != 0 {
        return EINVAL;
    }
    let t = TimerFd {
        clock: clock as i32,
        next: None,
        interval: 0,
        expired: 0,
        generation: 0,
    };
    install(p, Target::TimerFd(Rc::new(RefCell::new(t))), flags)
}

fn timerfd_of(p: &Process, fd: i32) -> Result<Rc<RefCell<TimerFd>>, i64> {
    match target_of(p, fd) {
        Some(Target::TimerFd(t)) => Ok(t),
        Some(_) => Err(EINVAL),
        None => Err(EBADF),
    }
}

/// A timer's `struct itimerspec`: interval, then time to the next expiry.
pub(crate) fn itimerspec(interval: i128, remaining: Option<i128>) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[0..16].copy_from_slice(&timespec(interval));
    // An armed timer has at least 1 ns left (0 would mean disarmed).
    b[16..32].copy_from_slice(&timespec(remaining.map_or(0, |r| r.max(1))));
    b
}

/// `timerfd_settime(fd, flags, new, old)`.
pub(crate) fn timerfd_settime(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    flags: u64,
    new: u64,
    old: u64,
) -> i64 {
    if flags & !(TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET) != 0 {
        return EINVAL;
    }
    let t = match timerfd_of(p, fd) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let (interval, value) = match (read_timespec(p, new), read_timespec(p, new + 16)) {
        (Ok(i), Ok(v)) => (i, v),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    let mono = monotonic(host);
    let mut t = t.borrow_mut();
    t.update(mono);
    let previous = itimerspec(t.interval, t.next.map(|n| n - mono));
    t.expired = 0;
    t.interval = interval;
    t.next = (value != 0).then(|| deadline(host, t.clock, value, flags & TFD_TIMER_ABSTIME != 0));
    t.generation += 1;
    drop(t);
    if old != 0 {
        return write_or_fault(p, old, &previous, 0);
    }
    0
}

/// `timerfd_gettime(fd, cur)`.
pub(crate) fn timerfd_gettime(p: &mut Process, host: &mut dyn Host, fd: i32, cur: u64) -> i64 {
    let t = match timerfd_of(p, fd) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let mono = monotonic(host);
    let mut t = t.borrow_mut();
    t.update(mono);
    let spec = itimerspec(t.interval, t.next.map(|n| n - mono));
    drop(t);
    write_or_fault(p, cur, &spec, 0)
}

/// `signalfd4(fd, mask, sizemask, flags)`: a new signalfd (`fd` = -1) or a
/// new mask for an existing one.
pub(crate) fn signalfd4(p: &mut Process, fd: i32, mask: u64, size: u64, flags: u64) -> i64 {
    if size != 8 || flags & !u64::from(O_NONBLOCK | O_CLOEXEC) != 0 {
        return EINVAL;
    }
    let mask = match read_mask(p, mask) {
        Ok(m) => m.unwrap_or(0) & !UNBLOCKABLE,
        Err(e) => return e,
    };
    if fd == -1 {
        return install(
            p,
            Target::SignalFd(Rc::new(RefCell::new(SignalFd { mask }))),
            flags,
        );
    }
    match target_of(p, fd) {
        Some(Target::SignalFd(s)) => {
            s.borrow_mut().mask = mask;
            i64::from(fd)
        }
        Some(_) => EINVAL,
        None => EBADF,
    }
}

/// Reading a signalfd: the pending signals of its mask, one
/// `signalfd_siginfo` each.
pub(crate) fn signalfd_read(
    p: &mut Process,
    s: &SignalFd,
    max: usize,
    nonblock: bool,
) -> Result<Vec<u8>, SyscallResult> {
    if max < SIGNALFD_INFO_SIZE {
        return Err(EINVAL.into());
    }
    let mut out = Vec::new();
    while out.len() + SIGNALFD_INFO_SIZE <= max {
        let Some(info) = p.sig.next_in(s.mask).and_then(|sig| p.sig.dequeue(sig)) else {
            break;
        };
        out.extend_from_slice(&info.signalfd_record());
    }
    if out.is_empty() {
        return Err(if nonblock {
            EAGAIN.into()
        } else {
            SyscallResult::Block(BlockReason::Retry)
        });
    }
    Ok(out)
}

/// Reading an eventfd: the counter (or 1, as a semaphore).
pub(crate) fn eventfd_read(
    e: &mut EventFd,
    max: usize,
    nonblock: bool,
) -> Result<Vec<u8>, SyscallResult> {
    if max < 8 {
        return Err(EINVAL.into());
    }
    if e.count == 0 {
        return Err(if nonblock {
            EAGAIN.into()
        } else {
            SyscallResult::Block(BlockReason::Retry)
        });
    }
    let value = if e.semaphore { 1 } else { e.count };
    e.count -= value;
    e.generation += 1;
    Ok(value.to_le_bytes().to_vec())
}

/// Writing an eventfd: adds to the counter. Returns `None` when the
/// counter has no room and the write must wait.
pub(crate) fn eventfd_write(e: &mut EventFd, data: &[u8]) -> Option<i64> {
    let Ok(bytes) = <[u8; 8]>::try_from(data.get(..8).unwrap_or(&[])) else {
        return Some(EINVAL);
    };
    let value = u64::from_le_bytes(bytes);
    if value == u64::MAX {
        return Some(EINVAL);
    }
    if e.count.checked_add(value).is_none_or(|n| n > u64::MAX - 1) {
        return None;
    }
    e.count += value;
    e.generation += 1;
    Some(8)
}

/// Reading a timerfd: the expirations since the last read.
pub(crate) fn timerfd_read(
    p: &mut Process,
    host: &mut dyn Host,
    t: &mut TimerFd,
    max: usize,
    nonblock: bool,
) -> Result<Vec<u8>, SyscallResult> {
    if max < 8 {
        return Err(EINVAL.into());
    }
    t.update(monotonic(host));
    if t.expired == 0 {
        if nonblock {
            return Err(EAGAIN.into());
        }
        p.wake_hint = t.next;
        return Err(SyscallResult::Block(BlockReason::Retry));
    }
    let n = std::mem::take(&mut t.expired);
    Ok(n.to_le_bytes().to_vec())
}

/// `rt_sigtimedwait(set, info, timeout, sigsetsize)`: takes a pending
/// signal of `set` without running its handler.
pub(crate) fn rt_sigtimedwait(
    p: &mut Process,
    host: &mut dyn Host,
    a: [u64; 6],
) -> Result<i64, SyscallResult> {
    if a[3] != 8 {
        return Err(EINVAL.into());
    }
    let set = read_mask(p, a[0])?.unwrap_or(0) & !UNBLOCKABLE;
    if let Some(info) = p.sig.next_in(set).and_then(|sig| p.sig.dequeue(sig)) {
        done(p);
        if a[1] != 0 && p.mem.write(a[1], info.bytes()).is_err() {
            return Ok(EFAULT);
        }
        return Ok(i64::from(info.signo()));
    }
    let timeout = if a[2] == 0 {
        None
    } else {
        Some(read_timespec(p, a[2])?)
    };
    wait(p, host, timeout, Ready::default())?;
    done(p);
    Ok(EAGAIN)
}

// ---- Snapshots ----------------------------------------------------------

use crate::snapshot::{Reader, Result as SnapResult, Writer};

/// A watch read from a snapshot, waiting for the descriptions to exist.
pub(crate) struct PendingWatch {
    pub epoll: Rc<RefCell<Epoll>>,
    pub fd: i32,
    pub description: u32,
    events: u32,
    data: u64,
    last_mask: u32,
    last_generation: u64,
}

impl PendingWatch {
    pub fn attach(self, description: &Rc<RefCell<Description>>) {
        self.epoll.borrow_mut().entries.insert(
            self.fd,
            Interest {
                description: Rc::downgrade(description),
                events: self.events,
                data: self.data,
                last_mask: self.last_mask,
                last_generation: self.last_generation,
            },
        );
    }
}

impl Epoll {
    /// Writes the watches whose descriptions are still open, each by its
    /// number in the snapshot's list (`index`).
    pub(crate) fn save(
        &self,
        w: &mut Writer,
        index: &dyn Fn(&Rc<RefCell<Description>>) -> Option<u32>,
    ) {
        let live: Vec<(i32, &Interest, u32)> = self
            .entries
            .iter()
            .filter_map(|(&fd, i)| Some((fd, i, index(&i.description.upgrade()?)?)))
            .collect();
        w.usize(live.len());
        for (fd, i, d) in live {
            w.u32(fd as u32);
            w.u32(d);
            w.u32(i.events);
            w.u64(i.data);
            w.u32(i.last_mask);
            w.u64(i.last_generation);
        }
    }

    /// An empty instance, and its watches to attach once the descriptions
    /// exist.
    pub(crate) fn load(
        r: &mut Reader,
        pending: &mut Vec<PendingWatch>,
    ) -> SnapResult<Rc<RefCell<Epoll>>> {
        let epoll = Rc::new(RefCell::new(Epoll::default()));
        for _ in 0..r.len()? {
            pending.push(PendingWatch {
                epoll: Rc::clone(&epoll),
                fd: r.u32()? as i32,
                description: r.u32()?,
                events: r.u32()?,
                data: r.u64()?,
                last_mask: r.u32()?,
                last_generation: r.u64()?,
            });
        }
        Ok(epoll)
    }
}
