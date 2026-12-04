//! `futex`: the waiting and waking that thread libraries build mutexes,
//! condition variables, `pthread_join` and one-time initialization on.
//!
//! A waiting thread is blocked with its wait recorded
//! ([`FutexWait`](crate::process::FutexWait)); a wake marks it woken, and
//! the wait returns 0 when the thread runs again. Futexes are keyed by
//! process and address, so a futex in memory shared between processes
//! (`PTHREAD_PROCESS_SHARED`) does not wake waiters of another process.

use opencpu_interp::Memory;

use crate::errno::*;
use crate::host::Host;
use crate::process::{FutexWait, Process};
use crate::syscall::{BlockReason, SyscallResult};

const FUTEX_WAIT: u32 = 0;
const FUTEX_WAKE: u32 = 1;
const FUTEX_REQUEUE: u32 = 3;
const FUTEX_CMP_REQUEUE: u32 = 4;
const FUTEX_WAKE_OP: u32 = 5;
const FUTEX_WAIT_BITSET: u32 = 9;
const FUTEX_WAKE_BITSET: u32 = 10;
const FUTEX_PRIVATE_FLAG: u32 = 128;
const FUTEX_CLOCK_REALTIME: u32 = 256;

/// `futex(uaddr, op, val, timeout or val2, uaddr2, val3)`.
pub(crate) fn futex(p: &mut Process, host: &mut dyn Host, a: [u64; 6]) -> SyscallResult {
    let (uaddr, op, val) = (a[0], a[1] as u32, a[2] as u32);
    let (uaddr2, val3) = (a[4], a[5] as u32);
    let val2 = a[3] as u32;
    let realtime = op & FUTEX_CLOCK_REALTIME != 0;
    let r = match op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME) {
        FUTEX_WAIT => return wait(p, host, uaddr, val, a[3], u32::MAX, false, false),
        FUTEX_WAIT_BITSET => return wait(p, host, uaddr, val, a[3], val3, true, realtime),
        FUTEX_WAKE => i64::from(p.futex_wake(uaddr, val, u32::MAX)),
        FUTEX_WAKE_BITSET if val3 == 0 => EINVAL,
        FUTEX_WAKE_BITSET => i64::from(p.futex_wake(uaddr, val, val3)),
        FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
            let cmd = op & 0x7f;
            match read_u32(p, uaddr) {
                Err(e) => e,
                Ok(current) if cmd == FUTEX_CMP_REQUEUE && current != val3 => EAGAIN,
                Ok(_) => {
                    let woken = p.futex_wake(uaddr, val, u32::MAX);
                    i64::from(woken + p.futex_requeue(uaddr, uaddr2, val2))
                }
            }
        }
        FUTEX_WAKE_OP => wake_op(p, uaddr, val, val2, uaddr2, val3),
        _ => ENOSYS,
    };
    SyscallResult::Return(r)
}

fn read_u32(p: &mut Process, addr: u64) -> Result<u32, i64> {
    if !addr.is_multiple_of(4) {
        return Err(EINVAL);
    }
    let mut b = [0u8; 4];
    p.mem.read(addr, &mut b).map_err(|_| EFAULT)?;
    Ok(u32::from_le_bytes(b))
}

fn monotonic(host: &mut dyn Host) -> i128 {
    host.clock(1)
        .map_or(0, |(s, ns)| i128::from(s) * 1_000_000_000 + i128::from(ns))
}

/// `FUTEX_WAIT` (relative timeout on the monotonic clock) and
/// `FUTEX_WAIT_BITSET` (absolute timeout, monotonic or real-time clock).
/// Runs again on every retry: the recorded wait tells the first call from
/// the later ones.
#[allow(clippy::too_many_arguments)]
fn wait(
    p: &mut Process,
    host: &mut dyn Host,
    uaddr: u64,
    val: u32,
    timeout: u64,
    bitset: u32,
    absolute: bool,
    realtime: bool,
) -> SyscallResult {
    use SyscallResult::Return;
    if let Some(w) = p.futex {
        if w.woken {
            p.futex = None;
            p.sleep_until = None;
            return Return(0);
        }
        if p.sleep_until
            .is_some_and(|deadline| monotonic(host) >= deadline)
        {
            p.futex = None;
            p.sleep_until = None;
            return Return(ETIMEDOUT);
        }
        return SyscallResult::Block(BlockReason::Retry);
    }
    if bitset == 0 {
        return Return(EINVAL);
    }
    match read_u32(p, uaddr) {
        Err(e) => return Return(e),
        Ok(current) if current != val => return Return(EAGAIN),
        Ok(_) => {}
    }
    if timeout != 0 {
        let mut ts = [0u8; 16];
        if p.mem.read(timeout, &mut ts).is_err() {
            return Return(EFAULT);
        }
        let sec = i64::from_le_bytes(ts[0..8].try_into().unwrap());
        let nsec = i64::from_le_bytes(ts[8..16].try_into().unwrap());
        if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
            return Return(EINVAL);
        }
        let t = i128::from(sec) * 1_000_000_000 + i128::from(nsec);
        let now = monotonic(host);
        p.sleep_until = Some(if !absolute {
            now + t
        } else if realtime {
            let real = host
                .clock(0)
                .map_or(0, |(s, ns)| i128::from(s) * 1_000_000_000 + i128::from(ns));
            now + (t - real)
        } else {
            t
        });
    }
    p.futex = Some(FutexWait {
        addr: uaddr,
        bitset,
        woken: false,
        seq: p.futex_seq,
    });
    p.futex_seq += 1;
    SyscallResult::Block(BlockReason::Retry)
}

/// `FUTEX_WAKE_OP`: changes `*uaddr2`, wakes `val` waiters on `uaddr`, and
/// `val2` on `uaddr2` if the old value of `*uaddr2` passes the comparison
/// encoded in `val3`.
fn wake_op(p: &mut Process, uaddr: u64, val: u32, val2: u32, uaddr2: u64, val3: u32) -> i64 {
    let old = match read_u32(p, uaddr2) {
        Ok(v) => v,
        Err(e) => return e,
    };
    // val3: op (4 bits, 8 = shift the argument), cmp (4), oparg (12),
    // cmparg (12).
    let sext12 = |x: u32| (((x & 0xfff) << 20) as i32 >> 20) as u32;
    let mut oparg = sext12(val3 >> 12);
    let cmparg = sext12(val3);
    let op = (val3 >> 28) & 0xf;
    if op & 8 != 0 {
        oparg = 1u32.wrapping_shl(oparg);
    }
    let new = match op & 7 {
        0 => oparg,
        1 => old.wrapping_add(oparg),
        2 => old | oparg,
        3 => old & !oparg,
        4 => old ^ oparg,
        _ => return ENOSYS,
    };
    if p.mem.write(uaddr2, &new.to_le_bytes()).is_err() {
        return EFAULT;
    }
    let (o, c) = (old as i32, cmparg as i32);
    let pass = match (val3 >> 24) & 0xf {
        0 => o == c,
        1 => o != c,
        2 => o < c,
        3 => o <= c,
        4 => o > c,
        5 => o >= c,
        _ => return ENOSYS,
    };
    let mut woken = p.futex_wake(uaddr, val, u32::MAX);
    if pass {
        woken += p.futex_wake(uaddr2, val2, u32::MAX);
    }
    i64::from(woken)
}
