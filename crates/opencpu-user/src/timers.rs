//! Timers that send signals: `setitimer`/`getitimer` (`ITIMER_REAL`, what
//! `alarm` uses) and POSIX timers (`timer_create`…).
//!
//! A process's timers count down on the host's monotonic clock; the
//! scheduler checks them ([`Process::fire_timers`]) and tells the host when
//! the next one is due ([`Process::timer_deadline`]). They are not
//! inherited by `fork`; `execve` keeps `ITIMER_REAL` and deletes POSIX
//! timers, as on Linux. The CPU-time timers (`ITIMER_VIRTUAL`,
//! `ITIMER_PROF`, CPU-time clocks) are not supported (`EINVAL`).
//!
//! A POSIX timer's signal carries `SI_TIMER`, the timer's id and its
//! `sigev_value`; while it is still pending, further expirations count as
//! overruns instead of queueing more signals, as on Linux.
//!
//! [`Process::fire_timers`]: crate::process::Process
//! [`Process::timer_deadline`]: crate::process::Process::timer_deadline

use std::collections::BTreeMap;

use opencpu_interp::Memory;

use crate::errno::*;
use crate::events::{deadline, itimerspec, monotonic, read_timespec, timer_clock};
use crate::host::Host;
use crate::process::{Pid, Process};
use crate::signal::{self, SigInfo};
use crate::syscall::{read_guest, write_if_nonnull, write_or_fault};

const ITIMER_REAL: u64 = 0;
use crate::signal::SIGALRM;
const TIMER_ABSTIME: u64 = 1;

const SIGEV_SIGNAL: i32 = 0;
const SIGEV_NONE: i32 = 1;
const SIGEV_THREAD_ID: i32 = 4;

/// One countdown: the next expiry (monotonic nanoseconds; `None` when
/// disarmed) and the period (0 for one shot).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Countdown {
    pub next: Option<i128>,
    pub interval: i128,
}

impl Countdown {
    /// Expirations up to `now` (re-arming a periodic timer).
    fn expire(&mut self, now: i128) -> u64 {
        let Some(next) = self.next else {
            return 0;
        };
        if now < next {
            return 0;
        }
        if self.interval > 0 {
            let n = (now - next) / self.interval + 1;
            self.next = Some(next + n * self.interval);
            n as u64
        } else {
            self.next = None;
            1
        }
    }
}

/// Where a POSIX timer's expiry goes.
#[derive(Clone, Copy, Debug)]
enum Notify {
    None,
    /// A signal to the process.
    Process(u8),
    /// A signal to one thread (`SIGEV_THREAD_ID`).
    Thread(u8, Pid),
}

#[derive(Clone, Debug)]
struct PosixTimer {
    clock: i32,
    countdown: Countdown,
    notify: Notify,
    /// Expirations beyond the first of the last signal (`timer_getoverrun`).
    overrun: u32,
    /// `sigev_value`, given to the handler in `si_value`.
    value: u64,
}

/// A process's timers.
#[derive(Clone, Debug, Default)]
pub(crate) struct Timers {
    real: Countdown,
    posix: BTreeMap<i32, PosixTimer>,
}

impl Timers {
    pub fn is_empty(&self) -> bool {
        self.real.next.is_none() && self.posix.is_empty()
    }

    /// After `execve`: POSIX timers go, `ITIMER_REAL` stays.
    pub fn exec(&mut self) {
        self.posix.clear();
    }

    /// The earliest expiry.
    pub fn next(&self) -> Option<i128> {
        self.real
            .next
            .into_iter()
            .chain(self.posix.values().filter_map(|t| t.countdown.next))
            .min()
    }

    /// The signals due by `now`: `(signal, thread)`, the thread for
    /// `SIGEV_THREAD_ID` timers.
    pub fn expire(&mut self, now: i128) -> Vec<(SigInfo, Option<Pid>)> {
        let mut out = Vec::new();
        if self.real.expire(now) > 0 {
            out.push((SigInfo::kernel(SIGALRM), None));
        }
        for (&id, t) in self.posix.iter_mut() {
            let n = t.countdown.expire(now);
            if n == 0 {
                continue;
            }
            t.overrun = (n - 1).min(u64::from(i32::MAX as u32)) as u32;
            let info = |sig| SigInfo::timer(sig, id, t.overrun, t.value);
            match t.notify {
                Notify::None => {}
                Notify::Process(sig) => out.push((info(sig), None)),
                Notify::Thread(sig, tid) => out.push((info(sig), Some(tid))),
            }
        }
        out
    }
}

/// A `struct timeval` in guest memory, as nanoseconds.
fn read_timeval(p: &mut Process, addr: u64) -> Result<i128, i64> {
    let b = read_guest(p, addr, 16)?;
    let sec = i64::from_le_bytes(b[0..8].try_into().unwrap());
    let usec = i64::from_le_bytes(b[8..16].try_into().unwrap());
    if sec < 0 || !(0..1_000_000).contains(&usec) {
        return Err(EINVAL);
    }
    Ok(i128::from(sec) * 1_000_000_000 + i128::from(usec) * 1000)
}

/// A countdown as a `struct itimerval` (interval, then time left).
fn itimerval(c: Countdown, now: i128) -> [u8; 32] {
    let tv = |ns: i128| {
        let ns = ns.max(0);
        let mut b = [0u8; 16];
        b[0..8].copy_from_slice(&((ns / 1_000_000_000) as i64).to_le_bytes());
        // Round up, so an armed timer never reads as disarmed.
        b[8..16].copy_from_slice(&(((ns % 1_000_000_000 + 999) / 1000) as i64).to_le_bytes());
        b
    };
    let mut b = [0u8; 32];
    b[0..16].copy_from_slice(&tv(c.interval));
    b[16..32].copy_from_slice(&tv(c.next.map_or(0, |n| (n - now).max(1000))));
    b
}

/// `getitimer(which, value)`.
pub(crate) fn getitimer(p: &mut Process, host: &mut dyn Host, which: u64, value: u64) -> i64 {
    if which != ITIMER_REAL {
        return EINVAL;
    }
    let now = monotonic(host);
    p.timers.real.expire(now);
    let v = itimerval(p.timers.real, now);
    write_or_fault(p, value, &v, 0)
}

/// `setitimer(which, new, old)`.
pub(crate) fn setitimer(
    p: &mut Process,
    host: &mut dyn Host,
    which: u64,
    new: u64,
    old: u64,
) -> i64 {
    if which != ITIMER_REAL {
        return EINVAL;
    }
    let (interval, value) = match (read_timeval(p, new), read_timeval(p, new + 16)) {
        (Ok(i), Ok(v)) => (i, v),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    let now = monotonic(host);
    let previous = itimerval(p.timers.real, now);
    p.timers.real = Countdown {
        next: (value != 0).then_some(now + value),
        interval,
    };
    write_if_nonnull(p, old, &previous)
}

/// `timer_create(clockid, sevp, timerid)`.
pub(crate) fn timer_create(p: &mut Process, clock: u64, sevp: u64, idp: u64) -> i64 {
    let clock = clock as i32;
    if !timer_clock(clock) {
        return EINVAL;
    }
    let id = (0..i32::MAX)
        .find(|i| !p.timers.posix.contains_key(i))
        .unwrap_or(0);
    // Without a sigevent: SIGALRM, with the timer's id as its value.
    let mut value = id as u64;
    let notify = if sevp == 0 {
        Notify::Process(SIGALRM)
    } else {
        // struct sigevent: value (8), signo (4), notify (4), tid (4)…
        let b = match read_guest(p, sevp, 20) {
            Ok(b) => b,
            Err(e) => return e,
        };
        let signo = i32::from_le_bytes(b[8..12].try_into().unwrap());
        let kind = i32::from_le_bytes(b[12..16].try_into().unwrap());
        let tid = u32::from_le_bytes(b[16..20].try_into().unwrap());
        value = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let valid = (1..=i32::from(signal::NSIG)).contains(&signo);
        match kind {
            SIGEV_NONE => Notify::None,
            SIGEV_SIGNAL if valid => Notify::Process(signo as u8),
            SIGEV_THREAD_ID if valid => Notify::Thread(signo as u8, tid),
            _ => return EINVAL,
        }
    };
    if p.mem.write(idp, &id.to_le_bytes()).is_err() {
        return EFAULT;
    }
    p.timers.posix.insert(
        id,
        PosixTimer {
            clock,
            countdown: Countdown::default(),
            notify,
            overrun: 0,
            value,
        },
    );
    0
}

/// `timer_settime(timerid, flags, new, old)`.
pub(crate) fn timer_settime(
    p: &mut Process,
    host: &mut dyn Host,
    id: u64,
    flags: u64,
    new: u64,
    old: u64,
) -> i64 {
    let id = id as i32;
    let Some(clock) = p.timers.posix.get(&id).map(|t| t.clock) else {
        return EINVAL;
    };
    let (interval, value) = match (read_timespec(p, new), read_timespec(p, new + 16)) {
        (Ok(i), Ok(v)) => (i, v),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    let now = monotonic(host);
    let next = (value != 0).then(|| deadline(host, clock, value, flags & TIMER_ABSTIME != 0));
    let t = p.timers.posix.get_mut(&id).expect("checked above");
    t.countdown.expire(now);
    let previous = itimerspec(t.countdown.interval, t.countdown.next.map(|n| n - now));
    t.countdown = Countdown { next, interval };
    t.overrun = 0;
    write_if_nonnull(p, old, &previous)
}

/// `timer_gettime(timerid, cur)`.
pub(crate) fn timer_gettime(p: &mut Process, host: &mut dyn Host, id: u64, cur: u64) -> i64 {
    let now = monotonic(host);
    let Some(t) = p.timers.posix.get_mut(&(id as i32)) else {
        return EINVAL;
    };
    t.countdown.expire(now);
    let spec = itimerspec(t.countdown.interval, t.countdown.next.map(|n| n - now));
    write_or_fault(p, cur, &spec, 0)
}

/// `timer_getoverrun(timerid)`.
pub(crate) fn timer_getoverrun(p: &mut Process, id: u64) -> i64 {
    p.timers
        .posix
        .get(&(id as i32))
        .map_or(EINVAL, |t| i64::from(t.overrun))
}

/// `timer_delete(timerid)`.
pub(crate) fn timer_delete(p: &mut Process, id: u64) -> i64 {
    if p.timers.posix.remove(&(id as i32)).is_some() {
        0
    } else {
        EINVAL
    }
}

// ---- Snapshots ----------------------------------------------------------

use crate::snapshot::{Reader, Result as SnapResult, SnapshotError, Writer};

fn save_countdown(w: &mut Writer, c: &Countdown) {
    w.opt_i128(c.next);
    w.i128(c.interval);
}

fn load_countdown(r: &mut Reader) -> SnapResult<Countdown> {
    Ok(Countdown {
        next: r.opt_i128()?,
        interval: r.i128()?,
    })
}

impl Timers {
    pub(crate) fn save(&self, w: &mut Writer) {
        save_countdown(w, &self.real);
        w.usize(self.posix.len());
        for (&id, t) in &self.posix {
            w.u32(id as u32);
            w.u32(t.clock as u32);
            save_countdown(w, &t.countdown);
            match t.notify {
                Notify::None => w.u8(0),
                Notify::Process(sig) => {
                    w.u8(1);
                    w.u8(sig);
                }
                Notify::Thread(sig, tid) => {
                    w.u8(2);
                    w.u8(sig);
                    w.u32(tid);
                }
            }
            w.u32(t.overrun);
            w.u64(t.value);
        }
    }

    pub(crate) fn load(r: &mut Reader) -> SnapResult<Timers> {
        let real = load_countdown(r)?;
        let mut posix = BTreeMap::new();
        for _ in 0..r.len()? {
            let id = r.u32()? as i32;
            let clock = r.u32()? as i32;
            let countdown = load_countdown(r)?;
            let notify = match r.u8()? {
                0 => Notify::None,
                1 => Notify::Process(r.u8()?),
                2 => Notify::Thread(r.u8()?, r.u32()?),
                _ => return Err(SnapshotError::Format("bad timer".into())),
            };
            posix.insert(
                id,
                PosixTimer {
                    clock,
                    countdown,
                    notify,
                    overrun: r.u32()?,
                    value: r.u64()?,
                },
            );
        }
        Ok(Timers { real, posix })
    }
}
